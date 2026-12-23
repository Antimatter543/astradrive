use std::hash::{BuildHasher, Hasher, RandomState};
use std::time::{Duration, SystemTime};

use astradrive_application::ports::{
    AccessToken, ChangedItems, DriveAccountInfo, DriveService, FileReader, ItemChange, PortError,
    Trashed, UploadTarget,
};
use astradrive_domain::{
    Account, AccountId, Capabilities, Drive, DriveItem, DriveItemId, DriveKind, Email, ItemKind,
    StorageQuota, TrashedItem,
};
use jiff::Timestamp;
use oauth2::reqwest::{Method, StatusCode, header};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use url::Url;

use crate::ANSWER_TIMEOUT;

const API: &str = "https://www.googleapis.com/drive/v3";
const UPLOAD_API: &str = "https://www.googleapis.com/upload/drive/v3";
/// Resumable uploads send content in pieces; Drive wants multiples of 256 KiB.
const UPLOAD_CHUNK: usize = 32 * 256 * 1024;
/// Files up to this size are sent in one request, which takes a quarter less
/// time than two. Larger ones in a session, which goes on where it broke off.
const WHOLE_UP_TO: u64 = 1 << 20;
/// Enough to send one of them over the slowest connections.
const PIECE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Waits before trying a piece again when the connection breaks off.
const RETRY_WAITS: [Duration; 4] = [
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];
/// Ids asked for at once for new files.
const NEW_IDS: &str = "1000";
const ABOUT_FIELDS: &str = "user(displayName,emailAddress,permissionId),storageQuota(limit,usage)";
const FILE_FIELDS: &str = "id,name,mimeType,size,md5Checksum,modifiedTime,parents,webViewLink,\
     capabilities(canDownload,canEdit,canTrash,canRemoveMyDriveParent)";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
const SHORTCUT_MIME: &str = "application/vnd.google-apps.shortcut";
/// Docs, Sheets, Slides, Forms, Drawings…: no downloadable content.
const GOOGLE_APPS_MIME_PREFIX: &str = "application/vnd.google-apps.";

/// Drive's answer to a piece of an upload.
enum Piece {
    /// How many bytes it has.
    More(u64),
    Done(Box<File>),
}

/// Google Drive API v3 client.
#[derive(Clone)]
pub struct GoogleDrive {
    http: oauth2::reqwest::Client,
    /// For content: what takes long to send must not count as no answer.
    uploads: oauth2::reqwest::Client,
}

impl GoogleDrive {
    pub fn new(http: oauth2::reqwest::Client) -> Self {
        let uploads = crate::client_builder().build();
        let uploads = uploads.expect("TLS backend is available");
        Self { http, uploads }
    }

    async fn get<T: DeserializeOwned>(
        &self,
        token: &AccessToken,
        url: Url,
        query: &[(&str, &str)],
    ) -> Result<T, PortError> {
        let response = self
            .http
            .get(url)
            .query(query)
            .bearer_auth(token.secret())
            .send()
            .await
            .map_err(request_error)?;
        let response = check_status(response).await?;
        let body = response.bytes().await.map_err(request_error)?;
        serde_json::from_slice(&body).map_err(PortError::new)
    }

    /// Sends a JSON request and parses the JSON response.
    async fn send<T: DeserializeOwned>(
        &self,
        token: &AccessToken,
        method: Method,
        url: Url,
        query: &[(&str, &str)],
        body: &serde_json::Value,
    ) -> Result<T, PortError> {
        let response = self
            .http
            .request(method, url)
            .query(query)
            .bearer_auth(token.secret())
            .header(header::CONTENT_TYPE, "application/json; charset=UTF-8")
            .body(serde_json::to_vec(body).map_err(PortError::new)?)
            .send()
            .await
            .map_err(request_error)?;
        let response = check_status(response).await?;
        let bytes = response.bytes().await.map_err(request_error)?;
        serde_json::from_slice(&bytes).map_err(PortError::new)
    }

    /// Sends the content of a resumable upload session, piece by piece. A
    /// connection that breaks off is picked up where Drive says it got to.
    async fn send_content<R: FileReader>(
        &self,
        session: &str,
        size: u64,
        content: &mut R,
    ) -> Result<File, PortError> {
        let mut buf = vec![0; UPLOAD_CHUNK];
        // What Drive has, and what of `buf` it does not have yet.
        let mut received: u64 = 0;
        let mut piece = 0..0;
        let mut failures = 0;
        loop {
            if piece.is_empty() && received < size {
                let read = content.read(&mut buf).await?;
                if read == 0 {
                    return Err(PortError::new("file shrank during upload"));
                }
                piece = 0..read;
            }
            let answer = match piece.len() as u64 {
                0 => {
                    self.put_piece(session, format!("bytes */{size}"), &[])
                        .await
                }
                len => {
                    let range = format!("bytes {received}-{}/{size}", received + len - 1);
                    self.put_piece(session, range, &buf[piece.clone()]).await
                }
            };
            let has = match answer {
                Ok(Piece::Done(file)) => return Ok(*file),
                Ok(Piece::More(has)) => has,
                Err(e) if e.is_unreachable() && failures < RETRY_WAITS.len() => {
                    tokio::time::sleep(RETRY_WAITS[failures]).await;
                    failures += 1;
                    // How far did it get?
                    match self
                        .put_piece(session, format!("bytes */{size}"), &[])
                        .await
                    {
                        Ok(Piece::Done(file)) => return Ok(*file),
                        Ok(Piece::More(has)) => has,
                        Err(e) if e.is_unreachable() => continue,
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            };
            let taken = has
                .checked_sub(received)
                .and_then(|taken| usize::try_from(taken).ok())
                .filter(|taken| *taken <= piece.len())
                .ok_or_else(|| PortError::new("Drive lost part of the upload"))?;
            if taken > 0 {
                failures = 0;
            } else if failures < RETRY_WAITS.len() {
                failures += 1;
            } else {
                return Err(PortError::new("the upload does not advance"));
            }
            received = has;
            piece.start += taken;
        }
    }

    async fn put_piece(
        &self,
        session: &str,
        range: String,
        piece: &[u8],
    ) -> Result<Piece, PortError> {
        let response = self
            .uploads
            .put(session)
            .timeout(ANSWER_TIMEOUT + PIECE_TIMEOUT)
            .header(header::CONTENT_RANGE, range)
            // Not implied for an empty body, and Drive requires it.
            .header(header::CONTENT_LENGTH, piece.len())
            .body(piece.to_vec())
            .send()
            .await
            .map_err(request_error)?;
        if response.status() == StatusCode::PERMANENT_REDIRECT {
            // "Resume incomplete": what it has so far, e.g. "bytes=0-42", or
            // no such header if nothing.
            let range = response.headers().get(header::RANGE);
            let last = range
                .and_then(|r| r.to_str().ok())
                .and_then(|r| r.rsplit_once('-')?.1.parse::<u64>().ok());
            return Ok(Piece::More(last.map_or(0, |last| last + 1)));
        }
        let response = check_status(response).await?;
        let bytes = response.bytes().await.map_err(request_error)?;
        serde_json::from_slice(&bytes)
            .map(|file| Piece::Done(Box::new(file)))
            .map_err(PortError::new)
    }

    /// Follows `nextPageToken` until every page of a list request is fetched.
    async fn get_all<T, P>(
        &self,
        token: &AccessToken,
        url: Url,
        query: &[(&str, &str)],
        mut items: impl FnMut(P) -> (Vec<T>, Option<String>),
    ) -> Result<Vec<T>, PortError>
    where
        P: DeserializeOwned,
    {
        let mut all = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let mut page_query = query.to_vec();
            if let Some(page) = &page_token {
                page_query.push(("pageToken", page));
            }
            let (batch, next) = items(self.get(token, url.clone(), &page_query).await?);
            all.extend(batch);
            match next {
                Some(next) => page_token = Some(next),
                None => return Ok(all),
            }
        }
    }
}

/// A file's details and its content as one request body, and the type of that.
/// Drive tells the type of the file by its name and content.
async fn both<R: FileReader>(
    metadata: &[u8],
    size: u64,
    content: &mut R,
) -> Result<(String, Vec<u8>), PortError> {
    // Random, so no content has it in it.
    let random = || RandomState::new().build_hasher().finish();
    let boundary = format!("{:016x}{:016x}", random(), random());
    let first = format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n");
    let mut body = first.into_bytes();
    body.extend_from_slice(metadata);
    let next = format!("\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n");
    body.extend_from_slice(next.as_bytes());
    let mut at = body.len();
    body.resize(at + usize::try_from(size).map_err(PortError::new)?, 0);
    while at < body.len() {
        match content.read(&mut body[at..]).await? {
            0 => return Err(PortError::new("file shrank during upload")),
            read => at += read,
        }
    }
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    Ok((format!("multipart/related; boundary={boundary}"), body))
}

/// A request that got no complete answer: told apart from what Drive answers
/// with, as repeating it once the connection is back is all it takes.
pub(crate) fn request_error(e: oauth2::reqwest::Error) -> PortError {
    if e.is_builder() || e.is_decode() {
        PortError::new(e)
    } else {
        PortError::unreachable(e)
    }
}

/// Turns an error response into a `PortError` with Google's message.
async fn check_status(
    response: oauth2::reqwest::Response,
) -> Result<oauth2::reqwest::Response, PortError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.bytes().await.map_err(request_error)?;
    let (message, reasons) = match serde_json::from_slice::<ApiError>(&body) {
        Ok(e) => (e.error.message, e.error.errors),
        Err(_) => (String::from_utf8_lossy(&body).into_owned(), Vec::new()),
    };
    let message = format!("HTTP {status}: {message}");
    // Google asks to slow down with either status.
    let too_fast = status == StatusCode::TOO_MANY_REQUESTS
        || reasons.iter().any(|e| {
            matches!(
                e.reason.as_deref(),
                Some("rateLimitExceeded" | "userRateLimitExceeded")
            )
        });
    Err(if status.is_server_error() || too_fast {
        // Nothing is wrong with the request: worth repeating later.
        PortError::unreachable(message)
    } else if status == StatusCode::NOT_FOUND {
        PortError::not_found(message)
    } else if status == StatusCode::UNAUTHORIZED {
        PortError::unauthorized(message)
    } else {
        PortError::new(message)
    })
}

fn upload_endpoint(segments: &[&str]) -> Url {
    let mut url = Url::parse(UPLOAD_API).expect("valid URL");
    url.path_segments_mut().expect("base URL").extend(segments);
    url
}

fn endpoint(segments: &[&str]) -> Url {
    let mut url = Url::parse(API).expect("valid URL");
    // Path segments are percent-encoded, so ids cannot alter the path.
    url.path_segments_mut().expect("base URL").extend(segments);
    url
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct About {
    user: User,
    storage_quota: Quota,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    display_name: Option<String>,
    email_address: String,
    /// Stable user id, unlike the email.
    permission_id: String,
}

/// The API encodes int64 values as strings.
#[derive(Deserialize)]
struct Quota {
    /// Absent when storage is unlimited.
    limit: Option<String>,
    usage: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    id: String,
    name: String,
    mime_type: String,
    size: Option<String>,
    md5_checksum: Option<String>,
    modified_time: Option<String>,
    #[serde(default)]
    parents: Vec<String>,
    web_view_link: Option<String>,
    capabilities: Option<FileCapabilities>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileCapabilities {
    can_download: Option<bool>,
    can_edit: Option<bool>,
    can_trash: Option<bool>,
    can_remove_my_drive_parent: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrashedFile {
    #[serde(flatten)]
    file: File,
    trashed_time: Option<String>,
    /// False for items trashed only because their folder was.
    explicitly_trashed: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrashList {
    next_page_token: Option<String>,
    #[serde(default)]
    files: Vec<TrashedFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileList {
    next_page_token: Option<String>,
    #[serde(default)]
    files: Vec<File>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveList {
    next_page_token: Option<String>,
    #[serde(default)]
    drives: Vec<SharedDrive>,
}

#[derive(Deserialize)]
struct SharedDrive {
    id: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartPageToken {
    start_page_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemChangeList {
    next_page_token: Option<String>,
    new_start_page_token: Option<String>,
    #[serde(default)]
    changes: Vec<Change>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    /// `file` or `drive` (a shared drive changed).
    change_type: Option<String>,
    file_id: Option<String>,
    /// No longer accessible (deleted, or access lost).
    #[serde(default)]
    removed: bool,
    file: Option<ChangedFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangedFile {
    #[serde(flatten)]
    file: File,
    #[serde(default)]
    trashed: bool,
    /// Trashed itself, not along with a folder it is in.
    explicitly_trashed: Option<bool>,
}

#[derive(Deserialize)]
struct ApiError {
    error: ApiErrorBody,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    message: String,
    #[serde(default)]
    errors: Vec<ApiErrorReason>,
}

#[derive(Deserialize)]
struct ApiErrorReason {
    reason: Option<String>,
}

#[derive(Deserialize)]
struct NewIds {
    ids: Vec<String>,
}

impl DriveService for GoogleDrive {
    async fn account_info(&self, token: &AccessToken) -> Result<DriveAccountInfo, PortError> {
        let about: About = self
            .get(token, endpoint(&["about"]), &[("fields", ABOUT_FIELDS)])
            .await?;
        about_to_info(about)
    }

    async fn drives(&self, token: &AccessToken) -> Result<Vec<Drive>, PortError> {
        let root: File = self
            .get(
                token,
                endpoint(&["files", "root"]),
                &[("fields", FILE_FIELDS)],
            )
            .await?;
        let mut drives = vec![Drive {
            root: DriveItemId::new(root.id),
            kind: DriveKind::MyDrive,
        }];
        let shared = self
            .get_all(
                token,
                endpoint(&["drives"]),
                &[
                    ("pageSize", "100"),
                    ("fields", "nextPageToken,drives(id,name)"),
                ],
                |page: DriveList| (page.drives, page.next_page_token),
            )
            .await?;
        drives.extend(shared.into_iter().map(|d| Drive {
            root: DriveItemId::new(d.id),
            kind: DriveKind::Shared { name: d.name },
        }));
        Ok(drives)
    }

    async fn children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        let q = format!(
            "'{}' in parents and trashed = false",
            escape_query(folder.as_str())
        );
        let fields = format!("nextPageToken,files({FILE_FIELDS})");
        let files = self
            .get_all(
                token,
                endpoint(&["files"]),
                &[
                    ("q", &q),
                    ("fields", &fields),
                    ("pageSize", "1000"),
                    ("corpora", "allDrives"),
                    ("includeItemsFromAllDrives", "true"),
                    ("supportsAllDrives", "true"),
                ],
                |page: FileList| (page.files, page.next_page_token),
            )
            .await?;
        files.into_iter().map(file_to_item).collect()
    }

    async fn look(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> Result<(DriveItem, Trashed), PortError> {
        let fields = format!("{FILE_FIELDS},trashed,explicitlyTrashed");
        let found: ChangedFile = self
            .get(
                token,
                endpoint(&["files", id.as_str()]),
                &[("fields", &fields), ("supportsAllDrives", "true")],
            )
            .await?;
        let trashed = match (found.trashed, found.explicitly_trashed) {
            (false, _) => Trashed::No,
            (true, Some(false)) => Trashed::WithFolder,
            (true, _) => Trashed::Itself,
        };
        Ok((file_to_item(found.file)?, trashed))
    }

    async fn changes_cursor(&self, token: &AccessToken) -> Result<String, PortError> {
        let start: StartPageToken = self
            .get(
                token,
                endpoint(&["changes", "startPageToken"]),
                &[("supportsAllDrives", "true")],
            )
            .await?;
        Ok(start.start_page_token)
    }

    async fn changed_items(
        &self,
        token: &AccessToken,
        cursor: &str,
    ) -> Result<ChangedItems, PortError> {
        let fields = format!(
            "nextPageToken,newStartPageToken,\
             changes(changeType,fileId,removed,file({FILE_FIELDS},trashed,explicitlyTrashed))"
        );
        let mut page = cursor.to_owned();
        let mut all = ChangedItems {
            changes: Vec::new(),
            drives_changed: false,
            cursor: String::new(),
        };
        loop {
            let list: ItemChangeList = self
                .get(
                    token,
                    endpoint(&["changes"]),
                    &[
                        ("pageToken", page.as_str()),
                        ("pageSize", "1000"),
                        ("supportsAllDrives", "true"),
                        ("includeItemsFromAllDrives", "true"),
                        ("fields", &fields),
                    ],
                )
                .await?;
            let (changes, drives_changed) = changes_to_items(list.changes)?;
            all.changes.extend(changes);
            all.drives_changed |= drives_changed;
            match (list.next_page_token, list.new_start_page_token) {
                (Some(next), _) => page = next,
                (None, Some(cursor)) => {
                    all.cursor = cursor;
                    return Ok(all);
                }
                (None, None) => {
                    return Err(PortError::new("change feed page without continuation"));
                }
            }
        }
    }

    async fn items_in(
        &self,
        token: &AccessToken,
        drive: &Drive,
    ) -> Result<Vec<DriveItem>, PortError> {
        let fields = format!("nextPageToken,files({FILE_FIELDS})");
        let mut query = vec![
            ("q", "trashed = false"),
            ("fields", fields.as_str()),
            ("pageSize", "1000"),
            ("supportsAllDrives", "true"),
        ];
        match drive.kind {
            // My Drive, and what others shared with the user.
            DriveKind::MyDrive => query.push(("corpora", "user")),
            DriveKind::Shared { .. } => query.extend([
                ("corpora", "drive"),
                ("driveId", drive.root.as_str()),
                ("includeItemsFromAllDrives", "true"),
            ]),
        }
        let files = self
            .get_all(token, endpoint(&["files"]), &query, |page: FileList| {
                (page.files, page.next_page_token)
            })
            .await?;
        files.into_iter().map(file_to_item).collect()
    }

    async fn create_folder(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        parent: &DriveItemId,
        name: &str,
    ) -> Result<DriveItem, PortError> {
        let body = serde_json::json!({ "id": id.as_str(), "name": name, "mimeType": FOLDER_MIME, "parents": [parent.as_str()] });
        let query = [("fields", FILE_FIELDS), ("supportsAllDrives", "true")];
        let file: File = self
            .send(token, Method::POST, endpoint(&["files"]), &query, &body)
            .await?;
        file_to_item(file)
    }

    async fn new_ids(&self, token: &AccessToken) -> Result<Vec<DriveItemId>, PortError> {
        let query = [("count", NEW_IDS), ("space", "drive"), ("type", "files")];
        let ids: NewIds = self
            .get(token, endpoint(&["files", "generateIds"]), &query)
            .await?;
        Ok(ids.ids.into_iter().map(DriveItemId::new).collect())
    }

    async fn upload<R: FileReader>(
        &self,
        token: &AccessToken,
        target: UploadTarget<'_>,
        size: u64,
        modified: SystemTime,
        content: &mut R,
    ) -> Result<DriveItem, PortError> {
        let modified = Timestamp::try_from(modified).map_err(PortError::new)?;
        let modified = format!("{modified:.3}");
        let (method, url, metadata) = match target {
            UploadTarget::New { id, parent, name } => (
                Method::POST,
                upload_endpoint(&["files"]),
                serde_json::json!({ "id": id.as_str(), "name": name, "parents": [parent.as_str()], "modifiedTime": modified }),
            ),
            UploadTarget::Existing(id) => (
                Method::PATCH,
                upload_endpoint(&["files", id.as_str()]),
                serde_json::json!({ "modifiedTime": modified }),
            ),
        };
        let metadata = serde_json::to_vec(&metadata).map_err(PortError::new)?;
        let whole = size <= WHOLE_UP_TO;
        let (client, kind) = match whole {
            true => (&self.uploads, "multipart"),
            false => (&self.http, "resumable"),
        };
        let query = [
            ("uploadType", kind),
            ("fields", FILE_FIELDS),
            ("supportsAllDrives", "true"),
        ];
        let request = client
            .request(method, url)
            .query(&query)
            .bearer_auth(token.secret());
        let request = if whole {
            let (kind, body) = both(&metadata, size, content).await?;
            request
                .timeout(ANSWER_TIMEOUT + PIECE_TIMEOUT)
                .header(header::CONTENT_TYPE, kind)
                .body(body)
        } else {
            request
                .header(header::CONTENT_TYPE, "application/json; charset=UTF-8")
                .header("X-Upload-Content-Length", size)
                .body(metadata)
        };
        let response = check_status(request.send().await.map_err(request_error)?).await?;
        if whole {
            let bytes = response.bytes().await.map_err(request_error)?;
            return file_to_item(serde_json::from_slice(&bytes).map_err(PortError::new)?);
        }
        let session = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| PortError::new("upload session without location"))?
            .to_owned();
        file_to_item(self.send_content(&session, size, content).await?)
    }

    async fn move_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: Option<&DriveItemId>,
        to: Option<&DriveItemId>,
        name: &str,
    ) -> Result<DriveItem, PortError> {
        let fields = format!("{FILE_FIELDS},trashed,explicitlyTrashed");
        let mut query = vec![("fields", fields.as_str()), ("supportsAllDrives", "true")];
        if let Some(to) = to {
            query.push(("addParents", to.as_str()));
            query.extend(from.map(|from| ("removeParents", from.as_str())));
        }
        let body = serde_json::json!({ "name": name });
        let moved: ChangedFile = self
            .send(
                token,
                Method::PATCH,
                endpoint(&["files", id.as_str()]),
                &query,
                &body,
            )
            .await?;
        // Out of a trashed folder: Drive marks it as trashed itself then.
        if to.is_some() && moved.explicitly_trashed == Some(true) {
            return self.restore(token, id).await;
        }
        file_to_item(moved.file)
    }

    async fn trash(&self, token: &AccessToken, id: &DriveItemId) -> Result<(), PortError> {
        let body = serde_json::json!({ "trashed": true });
        let query = [("fields", "id"), ("supportsAllDrives", "true")];
        let _: serde_json::Value = self
            .send(
                token,
                Method::PATCH,
                endpoint(&["files", id.as_str()]),
                &query,
                &body,
            )
            .await?;
        Ok(())
    }

    async fn download_range(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, PortError> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let response = self
            .http
            .get(endpoint(&["files", id.as_str()]))
            .query(&[("alt", "media"), ("supportsAllDrives", "true")])
            .bearer_auth(token.secret())
            .header(
                header::RANGE,
                format!("bytes={offset}-{}", offset + len - 1),
            )
            // Compressed, it would be the whole file.
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(request_error)?;
        if response.status() == StatusCode::RANGE_NOT_SATISFIABLE {
            return Ok(Vec::new()); // Starts past the end.
        }
        let ranged = response.status() == StatusCode::PARTIAL_CONTENT;
        let bytes = check_status(response)
            .await?
            .bytes()
            .await
            .map_err(request_error)?;
        if ranged {
            return Ok(bytes.into());
        }
        // The whole file came back: cut out the range.
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(bytes.len());
        let end = start
            .saturating_add(usize::try_from(len).unwrap_or(usize::MAX))
            .min(bytes.len());
        Ok(bytes[start..end].to_vec())
    }

    async fn trashed_items(&self, token: &AccessToken) -> Result<Vec<TrashedItem>, PortError> {
        let fields = format!("nextPageToken,files({FILE_FIELDS},trashedTime,explicitlyTrashed)");
        let files = self
            .get_all(
                token,
                endpoint(&["files"]),
                &[
                    ("q", "trashed = true"),
                    // trashedTime only exists for shared drive items; recency
                    // is the closest order Drive offers for the rest.
                    ("orderBy", "recency desc"),
                    ("fields", &fields),
                    ("pageSize", "1000"),
                    ("corpora", "allDrives"),
                    ("includeItemsFromAllDrives", "true"),
                    ("supportsAllDrives", "true"),
                ],
                |page: TrashList| (page.files, page.next_page_token),
            )
            .await?;
        trashed_to_items(files)
    }

    async fn restore(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        let body = serde_json::json!({ "trashed": false });
        let query = [("fields", FILE_FIELDS), ("supportsAllDrives", "true")];
        let file: File = self
            .send(
                token,
                Method::PATCH,
                endpoint(&["files", id.as_str()]),
                &query,
                &body,
            )
            .await?;
        file_to_item(file)
    }

    async fn remove_from_my_drive(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        parent: &DriveItemId,
    ) -> Result<(), PortError> {
        let query = [
            ("removeParents", parent.as_str()),
            ("fields", "id"),
            ("supportsAllDrives", "true"),
        ];
        let _: serde_json::Value = self
            .send(
                token,
                Method::PATCH,
                endpoint(&["files", id.as_str()]),
                &query,
                &serde_json::json!({}),
            )
            .await?;
        Ok(())
    }
}

/// Escapes a value inside single quotes in a Drive search query.
fn escape_query(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

fn about_to_info(about: About) -> Result<DriveAccountInfo, PortError> {
    Ok(DriveAccountInfo {
        account: Account {
            id: AccountId::new(about.user.permission_id),
            email: Email::parse(&about.user.email_address).map_err(PortError::new)?,
            display_name: about.user.display_name.filter(|name| !name.is_empty()),
        },
        quota: StorageQuota {
            usage: number(about.storage_quota.usage)?.unwrap_or(0),
            limit: number(about.storage_quota.limit)?,
        },
    })
}

fn number(value: Option<String>) -> Result<Option<u64>, PortError> {
    value
        .map(|v| v.parse::<u64>().map_err(PortError::new))
        .transpose()
}

/// Changes as items, and whether a shared drive changed. Trashed items count
/// as removed.
fn changes_to_items(changes: Vec<Change>) -> Result<(Vec<ItemChange>, bool), PortError> {
    let mut items = Vec::new();
    let mut drives_changed = false;
    for change in changes {
        if change.change_type.as_deref() == Some("drive") {
            drives_changed = true;
            continue;
        }
        let Some(id) = change.file_id else { continue };
        // Trashing a folder reports everything in it as trashed too. Those
        // stay, under the folder that left: restoring the folder brings them
        // back at once, rather than an empty folder until they are reported
        // again.
        let in_trashed_folder = |f: &ChangedFile| f.explicitly_trashed == Some(false);
        items.push(match change.file {
            Some(file) if !change.removed && (!file.trashed || in_trashed_folder(&file)) => {
                ItemChange::Changed(file_to_item(file.file)?)
            }
            _ => ItemChange::Removed(DriveItemId::new(id)),
        });
    }
    Ok((items, drives_changed))
}

fn trashed_to_items(files: Vec<TrashedFile>) -> Result<Vec<TrashedItem>, PortError> {
    files
        .into_iter()
        .filter(|f| f.explicitly_trashed.unwrap_or(true))
        .map(|f| {
            let trashed_at = f
                .trashed_time
                .as_deref()
                .map(parse_time)
                .transpose()
                .map_err(PortError::new)?;
            Ok(TrashedItem {
                item: file_to_item(f.file)?,
                trashed_at,
            })
        })
        .collect()
}

fn parse_time(time: &str) -> Result<SystemTime, jiff::Error> {
    time.parse::<Timestamp>()?.try_into()
}

fn file_to_item(file: File) -> Result<DriveItem, PortError> {
    let caps = file.capabilities.as_ref();
    let can =
        |get: fn(&FileCapabilities) -> Option<bool>, default| caps.and_then(get).unwrap_or(default);
    let can_download = can(|c| c.can_download, true);
    let capabilities = Capabilities {
        edit: can(|c| c.can_edit, false),
        trash: can(|c| c.can_trash, false),
        remove_from_my_drive: can(|c| c.can_remove_my_drive_parent, false),
    };
    let kind = match file.mime_type.as_str() {
        FOLDER_MIME => ItemKind::Folder,
        SHORTCUT_MIME => ItemKind::Shortcut,
        mime if mime.starts_with(GOOGLE_APPS_MIME_PREFIX) => match file.web_view_link {
            Some(url) => ItemKind::GoogleDoc { url },
            None => ItemKind::NotDownloadable,
        },
        _ if !can_download => ItemKind::NotDownloadable,
        _ => ItemKind::File {
            size: number(file.size)?.unwrap_or(0),
            md5: file.md5_checksum,
        },
    };
    let modified = match file.modified_time {
        Some(time) => parse_time(&time).map_err(PortError::new)?,
        None => SystemTime::UNIX_EPOCH,
    };
    Ok(DriveItem {
        id: DriveItemId::new(file.id),
        name: file.name,
        kind,
        modified,
        parents: file.parents.into_iter().map(DriveItemId::new).collect(),
        capabilities,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Content in pieces of at most 8 bytes.
    struct Content(Vec<u8>, usize);

    impl FileReader for Content {
        async fn read(&mut self, buf: &mut [u8]) -> Result<usize, PortError> {
            let len = (self.0.len() - self.1).min(8);
            buf[..len].copy_from_slice(&self.0[self.1..self.1 + len]);
            self.1 += len;
            Ok(len)
        }
    }

    /// An upload session that answers with `answer`, given what it has and a
    /// request's `Content-Range` and body; `None` breaks the connection off.
    async fn session(
        mut answer: impl FnMut(&mut Vec<u8>, &str, &[u8]) -> Option<String> + Send + 'static,
    ) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/session", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let mut has = Vec::new();
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0; 4096];
                while let Ok(n) = stream.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&request).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let field = |name: &str| {
                        head.lines()
                            .find_map(|l| l.strip_prefix(&format!("{name}: ")))
                            .unwrap()
                            .to_owned()
                    };
                    if body.len() < field("content-length").parse().unwrap() {
                        continue;
                    }
                    let Some(reply) = answer(&mut has, &field("content-range"), body.as_bytes())
                    else {
                        break;
                    };
                    stream.write_all(reply.as_bytes()).await.unwrap();
                    request.clear();
                }
            }
        });
        url
    }

    fn incomplete(has: &[u8]) -> String {
        let range = match has.len() {
            0 => String::new(),
            n => format!("Range: bytes=0-{}\r\n", n - 1),
        };
        format!("HTTP/1.1 308 Resume Incomplete\r\n{range}Content-Length: 0\r\n\r\n")
    }

    fn done() -> String {
        let file = r#"{"id":"1","name":"a","mimeType":"text/plain"}"#;
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{file}",
            file.len()
        )
    }

    async fn send(url: &str, content: &[u8]) -> Result<File, PortError> {
        let drive = GoogleDrive::new(crate::http_client());
        let mut reader = Content(content.to_vec(), 0);
        let send = drive.send_content(url, content.len() as u64, &mut reader);
        tokio::time::timeout(Duration::from_secs(20), send)
            .await
            .expect("still trying")
    }

    #[tokio::test]
    async fn an_upload_goes_on_from_what_drive_received() {
        let content = b"0123456789abcdefghij";
        let (tell, told) = std::sync::mpsc::channel();
        let mut requests = 0;
        let url = session(move |has, _, body| {
            requests += 1;
            match requests {
                // Only part of the first piece arrives.
                1 => has.extend_from_slice(&body[..3]),
                // The connection breaks off, though this one arrived.
                3 => {
                    has.extend_from_slice(body);
                    return None;
                }
                _ => has.extend_from_slice(body),
            }
            if has.len() < 20 {
                return Some(incomplete(has));
            }
            tell.send(has.clone()).unwrap();
            Some(done())
        })
        .await;

        send(&url, content).await.unwrap();
        assert_eq!(told.recv().unwrap(), content);
    }

    #[tokio::test]
    async fn a_small_file_goes_with_its_details() {
        let (kind, body) = both(br#"{"name":"a"}"#, 5, &mut Content(b"he\0lo".to_vec(), 0))
            .await
            .unwrap();
        let boundary = kind.rsplit_once('=').unwrap().1;
        let expected = format!(
            "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n\
             {{\"name\":\"a\"}}\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n\
             he\0lo\r\n--{boundary}--\r\n"
        );
        assert_eq!(String::from_utf8(body).unwrap(), expected);

        let shrunk = both(b"{}", 5, &mut Content(b"he".to_vec(), 0)).await;
        assert!(shrunk.is_err());
    }

    #[tokio::test]
    async fn an_upload_that_does_not_advance_ends() {
        let url = session(|has, _, _| Some(incomplete(has))).await;
        assert!(!send(&url, b"hello").await.unwrap_err().is_unreachable());
    }

    #[tokio::test]
    async fn an_empty_file_is_uploaded() {
        let url = session(|_, range, _| (range == "bytes */0").then(done)).await;
        send(&url, b"").await.unwrap();
    }

    #[tokio::test]
    async fn tells_what_went_wrong_apart() {
        let answer = |status: &str, reason: &str| {
            let body =
                format!(r#"{{"error":{{"message":"no","errors":[{{"reason":"{reason}"}}]}}}}"#);
            format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        for (status, reason, unreachable, not_found) in [
            ("404 Not Found", "notFound", false, true),
            ("403 Forbidden", "insufficientFilePermissions", false, false),
        ] {
            let reply = answer(status, reason);
            let url = session(move |_, _, _| Some(reply.clone())).await;
            let error = send(&url, b"").await.unwrap_err();
            assert_eq!(error.is_unreachable(), unreachable, "{status}");
            assert_eq!(error.is_not_found(), not_found, "{status}");
        }
        // Worth repeating: only asked once here, to not wait for retries.
        for (status, reason) in [
            ("503 Service Unavailable", "backendError"),
            ("403 Forbidden", "userRateLimitExceeded"),
        ] {
            let reply = answer(status, reason);
            let url = session(move |_, _, _| Some(reply.clone())).await;
            let drive = GoogleDrive::new(crate::http_client());
            let asked = drive.put_piece(&url, "bytes */0".into(), &[]).await;
            assert!(asked.is_err_and(|e| e.is_unreachable()), "{status}");
        }
    }

    #[test]
    fn parses_about_response() {
        let about = serde_json::from_str(
            r#"{"user":{"displayName":"Ana Souza","emailAddress":"Ana@Example.com","permissionId":"0123"},
                 "storageQuota":{"limit":"16106127360","usage":"5368709120"}}"#,
        )
        .unwrap();
        let info = about_to_info(about).unwrap();
        assert_eq!(info.account.id.as_str(), "0123");
        assert_eq!(info.account.email.as_str(), "ana@example.com");
        assert_eq!(info.account.display_name.as_deref(), Some("Ana Souza"));
        assert_eq!(
            info.quota,
            StorageQuota {
                usage: 5_368_709_120,
                limit: Some(16_106_127_360)
            }
        );
    }

    #[test]
    fn unlimited_storage_has_no_limit() {
        let about = serde_json::from_str(
            r#"{"user":{"emailAddress":"a@x.com","permissionId":"1"},"storageQuota":{"usage":"10"}}"#,
        )
        .unwrap();
        assert_eq!(about_to_info(about).unwrap().quota.limit, None);
    }

    #[test]
    fn reads_the_change_feed_item_by_item() {
        let changes: Vec<Change> = serde_json::from_str(
            r#"[{"changeType":"file","fileId":"1","removed":false,
                 "file":{"id":"1","name":"a.txt","mimeType":"text/plain","size":"3","parents":["p"]}},
                {"changeType":"file","fileId":"2","removed":false,
                 "file":{"id":"2","name":"b","mimeType":"text/plain","trashed":true}},
                {"changeType":"file","fileId":"3","removed":true},
                {"changeType":"file","fileId":"4","removed":false,
                 "file":{"id":"4","name":"c","mimeType":"text/plain","trashed":true,"explicitlyTrashed":true}},
                {"changeType":"file","fileId":"5","removed":false,
                 "file":{"id":"5","name":"in-folder.txt","mimeType":"text/plain","parents":["2"],
                         "trashed":true,"explicitlyTrashed":false}},
                {"changeType":"drive","driveId":"d"}]"#,
        )
        .unwrap();

        let (items, drives_changed) = changes_to_items(changes).unwrap();

        assert!(drives_changed);
        assert!(matches!(&items[0], ItemChange::Changed(i) if i.name == "a.txt"));
        assert_eq!(
            items[1..4],
            [
                ItemChange::Removed(DriveItemId::new("2")),
                ItemChange::Removed(DriveItemId::new("3")),
                ItemChange::Removed(DriveItemId::new("4"))
            ]
        );
        // Trashed along with its folder: kept, for when the folder is restored.
        assert!(matches!(&items[4], ItemChange::Changed(i) if i.name == "in-folder.txt"));
        assert_eq!(items.len(), 5);
    }

    fn item(json: &str) -> DriveItem {
        file_to_item(serde_json::from_str(json).unwrap()).unwrap()
    }

    #[test]
    fn maps_mime_types_to_item_kinds() {
        let folder = item(
            r#"{"id":"f","name":"Docs","mimeType":"application/vnd.google-apps.folder","parents":["root"]}"#,
        );
        assert_eq!(folder.kind, ItemKind::Folder);
        assert_eq!(folder.parents, [DriveItemId::new("root")]);

        let file = item(
            r#"{"id":"1","name":"a.pdf","mimeType":"application/pdf","size":"42","md5Checksum":"abc",
                "modifiedTime":"2024-05-01T12:00:00.500Z"}"#,
        );
        assert_eq!(
            file.kind,
            ItemKind::File {
                size: 42,
                md5: Some("abc".into())
            }
        );
        assert_eq!(
            file.modified,
            SystemTime::UNIX_EPOCH + Duration::from_millis(1_714_564_800_500)
        );

        let doc = item(
            r#"{"id":"2","name":"Budget","mimeType":"application/vnd.google-apps.spreadsheet",
                "webViewLink":"https://docs.google.com/spreadsheets/d/2"}"#,
        );
        assert_eq!(
            doc.kind,
            ItemKind::GoogleDoc {
                url: "https://docs.google.com/spreadsheets/d/2".into()
            }
        );

        let shortcut =
            item(r#"{"id":"3","name":"s","mimeType":"application/vnd.google-apps.shortcut"}"#);
        assert_eq!(shortcut.kind, ItemKind::Shortcut);

        let locked = item(
            r#"{"id":"4","name":"x.zip","mimeType":"application/zip","capabilities":{"canDownload":false}}"#,
        );
        assert_eq!(locked.kind, ItemKind::NotDownloadable);
    }

    #[test]
    fn reads_what_the_user_may_do() {
        let mine = item(
            r#"{"id":"1","name":"a","mimeType":"text/plain",
                "capabilities":{"canEdit":true,"canTrash":true,"canRemoveMyDriveParent":true}}"#,
        );
        assert_eq!(mine.capabilities, Capabilities::default());

        let theirs = item(
            r#"{"id":"2","name":"b","mimeType":"text/plain",
                "capabilities":{"canEdit":false,"canTrash":false,"canRemoveMyDriveParent":true}}"#,
        );
        assert_eq!(
            theirs.capabilities,
            Capabilities {
                edit: false,
                trash: false,
                remove_from_my_drive: true
            }
        );
        // Unknown means no: never attempt what Drive did not allow.
        let unknown = item(r#"{"id":"3","name":"c","mimeType":"text/plain"}"#);
        assert!(!unknown.capabilities.trash && !unknown.capabilities.edit);
    }

    #[test]
    fn lists_only_explicitly_trashed_items() {
        let page: TrashList = serde_json::from_str(
            r#"{"files":[
                {"id":"1","name":"Docs","mimeType":"application/vnd.google-apps.folder",
                 "trashedTime":"2026-10-20T10:00:00Z","explicitlyTrashed":true},
                {"id":"2","name":"inside.txt","mimeType":"text/plain","explicitlyTrashed":false}]}"#,
        )
        .unwrap();
        let items = trashed_to_items(page.files).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].item.name, "Docs");
        assert_eq!(items[0].trashed_at, parse_time("2026-10-20T10:00:00Z").ok());
    }

    #[test]
    fn ids_cannot_break_out_of_queries_or_paths() {
        assert_eq!(escape_query(r"a'b\c"), r"a\'b\\c");
        assert_eq!(
            endpoint(&["files", "../about"]).path(),
            "/drive/v3/files/..%2Fabout"
        );
    }
}
