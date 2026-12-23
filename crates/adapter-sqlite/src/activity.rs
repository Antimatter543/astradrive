//! What happened in each account's Drive.

use std::time::{Duration, SystemTime};

use astradrive_application::ports::{
    Activity, ActivityLog, Happened, Keep, Place, PortError, What,
};
use astradrive_domain::{AccountId, DriveItemId};
use rusqlite::{Connection, Row, params};

use crate::{SqliteDriveIndex, from_nanos, to_nanos};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS activity (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL,
    at         INTEGER NOT NULL,
    item_id    TEXT NOT NULL,
    name       TEXT NOT NULL,
    is_folder  INTEGER NOT NULL,
    folder_id  TEXT,
    here       INTEGER NOT NULL,
    what       TEXT NOT NULL,
    -- Why it was refused, or the id of the file in conflict.
    detail     TEXT,
    -- What was decided about a conflict, and when.
    kept       TEXT,
    kept_at    INTEGER
);
CREATE INDEX IF NOT EXISTS activity_by_account ON activity (account_id, seq);
CREATE INDEX IF NOT EXISTS activity_by_item ON activity (account_id, item_id);
";

/// How many are remembered per account.
const KEPT: i64 = 1000;
/// Edits closer together than this count as one: programs save by themselves
/// every few minutes.
const ONE_EDIT: Duration = Duration::from_secs(30 * 60);
/// How long what a decision did may take to come back from Drive.
const ECHO: Duration = Duration::from_secs(10 * 60);

const COLUMNS: &str = "seq, at, item_id, name, is_folder, folder_id, here, what, detail, kept";

fn keep_name(keep: Keep) -> &'static str {
    match keep {
        Keep::Mine => "mine",
        Keep::Drives => "drives",
        Keep::Both => "both",
    }
}

fn what_columns(what: &What) -> (&'static str, Option<&str>, Option<&'static str>) {
    match what {
        What::Added => ("added", None, None),
        What::Edited => ("edited", None, None),
        What::Renamed => ("renamed", None, None),
        What::Moved => ("moved", None, None),
        What::Deleted => ("deleted", None, None),
        What::Restored => ("restored", None, None),
        What::SavedElsewhere => ("saved_elsewhere", None, None),
        What::Refused(why) => ("refused", Some(why), None),
        What::Conflict { with, kept } => ("conflict", Some(with.as_str()), kept.map(keep_name)),
    }
}

fn row_to_activity(row: &Row<'_>) -> rusqlite::Result<Activity> {
    let what: String = row.get(7)?;
    let detail = || Ok::<_, rusqlite::Error>(row.get::<_, Option<String>>(8)?.unwrap_or_default());
    let what = match what.as_str() {
        "added" => What::Added,
        "edited" => What::Edited,
        "renamed" => What::Renamed,
        "moved" => What::Moved,
        "deleted" => What::Deleted,
        "restored" => What::Restored,
        "saved_elsewhere" => What::SavedElsewhere,
        "refused" => What::Refused(detail()?),
        "conflict" => What::Conflict {
            with: DriveItemId::new(detail()?),
            kept: match row.get::<_, Option<String>>(9)?.as_deref() {
                Some("mine") => Some(Keep::Mine),
                Some("drives") => Some(Keep::Drives),
                Some(_) => Some(Keep::Both),
                None => None,
            },
        },
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(Activity {
        seq: row.get(0)?,
        at: from_nanos(row.get(1)?),
        happened: Happened {
            id: DriveItemId::new(row.get::<_, String>(2)?),
            name: row.get(3)?,
            is_folder: row.get(4)?,
            folder: row.get::<_, Option<String>>(5)?.map(DriveItemId::new),
            place: match row.get(6)? {
                true => Place::Here,
                false => Place::Drive,
            },
            what,
        },
    })
}

fn list(
    connection: &Connection,
    account: &AccountId,
    only: &str,
    limit: i64,
) -> rusqlite::Result<Vec<Activity>> {
    connection
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM activity WHERE account_id = ?1 {only}
             ORDER BY seq DESC LIMIT ?2"
        ))?
        .query_map(params![account.as_str(), limit], row_to_activity)?
        .collect()
}

const UNDECIDED: &str = "what = 'conflict' AND kept IS NULL";

impl ActivityLog for SqliteDriveIndex {
    fn add(
        &self,
        account: &AccountId,
        happened: &[Happened],
        at: SystemTime,
    ) -> Result<(), PortError> {
        let account = account.as_str();
        let since = |ago| to_nanos(at.checked_sub(ago).unwrap_or(SystemTime::UNIX_EPOCH));
        self.write(|tx| {
            for one in happened {
                let (here, id) = (one.place == Place::Here, one.id.as_str());
                let echo = !here
                    && tx
                        .prepare_cached(
                            "SELECT 1 FROM activity WHERE account_id = ?1
                             AND what = 'conflict' AND kept IN ('mine', 'drives')
                             AND kept_at >= ?3 AND (item_id = ?2 OR detail = ?2)",
                        )?
                        .exists(params![account, id, since(ECHO)])?;
                if echo {
                    continue;
                }
                let (what, detail, kept) = what_columns(&one.what);
                if one.what == What::Edited {
                    tx.prepare_cached(
                        "DELETE FROM activity WHERE account_id = ?1 AND item_id = ?2
                         AND what = 'edited' AND here = ?3 AND at >= ?4",
                    )?
                    .execute(params![account, id, here, since(ONE_EDIT)])?;
                }
                tx.prepare_cached(
                    "INSERT INTO activity
                     (account_id, at, item_id, name, is_folder, folder_id, here, what, detail, kept)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                )?
                .execute(params![
                    account,
                    to_nanos(at),
                    id,
                    one.name,
                    one.is_folder,
                    one.folder.as_ref().map(DriveItemId::as_str),
                    here,
                    what,
                    detail,
                    kept,
                ])?;
            }
            tx.prepare_cached(&format!(
                "DELETE FROM activity WHERE account_id = ?1 AND NOT ({UNDECIDED})
                 AND seq <= (SELECT seq FROM activity WHERE account_id = ?1
                             ORDER BY seq DESC LIMIT 1 OFFSET ?2)"
            ))?
            .execute(params![account, KEPT])?;
            tx.commit()
        })
    }

    fn recent(&self, account: &AccountId, limit: usize) -> Result<Vec<Activity>, PortError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.read(|c| list(c, account, "", limit))
    }

    fn conflicts(&self, account: &AccountId) -> Result<Vec<Activity>, PortError> {
        self.read(|c| list(c, account, &format!("AND {UNDECIDED}"), i64::MAX))
    }

    fn decide(
        &self,
        account: &AccountId,
        conflict: i64,
        kept: Keep,
        at: SystemTime,
    ) -> Result<(), PortError> {
        self.write(|tx| {
            tx.execute(
                "UPDATE activity SET kept = ?3, kept_at = ?4 WHERE account_id = ?1 AND seq = ?2",
                params![account.as_str(), conflict, keep_name(kept), to_nanos(at)],
            )?;
            tx.commit()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn happened(id: &str, place: Place, what: What) -> Happened {
        Happened {
            id: DriveItemId::new(id),
            name: format!("{id}.txt"),
            is_folder: false,
            folder: Some(DriveItemId::new("docs")),
            place,
            what,
        }
    }

    fn at(minutes: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + minutes * 60)
    }

    fn whats(log: &SqliteDriveIndex, account: &AccountId) -> Vec<(String, What)> {
        let recent = log.recent(account, 100).unwrap().into_iter();
        recent
            .map(|a| (a.happened.id.to_string(), a.happened.what))
            .collect()
    }

    #[test]
    fn everything_comes_back_as_it_was_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let log = SqliteDriveIndex::open(&dir.path().join("index.sqlite3")).unwrap();
        let (ana, bob) = (AccountId::new("ana"), AccountId::new("bob"));
        let conflict = What::Conflict {
            with: DriveItemId::new("a"),
            kept: None,
        };
        let mut all = vec![
            happened("a", Place::Here, What::Added),
            happened("b", Place::Drive, What::Edited),
            happened("c", Place::Here, What::Refused("no".into())),
            happened("d", Place::Here, conflict),
            happened("e", Place::Drive, What::Deleted),
        ];
        all.extend(
            [
                What::Renamed,
                What::Moved,
                What::Restored,
                What::SavedElsewhere,
            ]
            .map(|what| Happened {
                is_folder: true,
                folder: None,
                ..happened("f", Place::Here, what)
            }),
        );
        log.add(&ana, &all, at(0)).unwrap();

        let recent = log.recent(&ana, 100).unwrap();
        assert!(recent.iter().all(|a| a.at == at(0)));
        let recent: Vec<_> = recent.into_iter().rev().map(|a| a.happened).collect();
        assert_eq!(recent, all);
        assert_eq!(log.recent(&ana, 2).unwrap().len(), 2);
        assert!(log.recent(&bob, 100).unwrap().is_empty());

        use astradrive_application::ports::DriveIndex;
        log.forget(&ana).unwrap();
        assert!(log.recent(&ana, 100).unwrap().is_empty());
    }

    #[test]
    fn edits_shortly_after_each_other_count_as_one() {
        let dir = tempfile::tempdir().unwrap();
        let log = SqliteDriveIndex::open(&dir.path().join("index.sqlite3")).unwrap();
        let ana = AccountId::new("ana");
        for (minute, id, place) in [
            (0, "a", Place::Here),
            (5, "b", Place::Here),
            (20, "a", Place::Here),
            (21, "a", Place::Drive),
            (70, "a", Place::Here),
        ] {
            let edit = [happened(id, place, What::Edited)];
            log.add(&ana, &edit, at(minute)).unwrap();
        }
        let recent = log.recent(&ana, 100).unwrap().into_iter();
        let recent: Vec<_> = recent
            .map(|a| (a.at, a.happened.id.to_string(), a.happened.place))
            .collect();
        assert_eq!(
            recent,
            [
                (at(70), "a".into(), Place::Here),
                (at(21), "a".into(), Place::Drive),
                (at(20), "a".into(), Place::Here),
                (at(5), "b".into(), Place::Here),
            ]
        );
    }

    #[test]
    fn conflicts_stay_until_decided_and_what_that_does_is_not_told_again() {
        let dir = tempfile::tempdir().unwrap();
        let log = SqliteDriveIndex::open(&dir.path().join("index.sqlite3")).unwrap();
        let ana = AccountId::new("ana");
        let conflict = What::Conflict {
            with: DriveItemId::new("a"),
            kept: None,
        };
        log.add(&ana, &[happened("copy", Place::Here, conflict)], at(0))
            .unwrap();
        // So many since that others are forgotten.
        let many: Vec<_> = (0..KEPT + 5)
            .map(|n| happened(&format!("x{n}"), Place::Drive, What::Added))
            .collect();
        log.add(&ana, &many, at(1)).unwrap();
        assert_eq!(log.recent(&ana, 9999).unwrap().len(), KEPT as usize + 1);
        let open = log.conflicts(&ana).unwrap();
        assert_eq!(open.len(), 1);

        log.decide(&ana, open[0].seq, Keep::Mine, at(2)).unwrap();
        assert!(log.conflicts(&ana).unwrap().is_empty());
        let echo = [
            happened("a", Place::Drive, What::Edited),
            happened("copy", Place::Drive, What::Deleted),
            happened("z", Place::Drive, What::Added),
        ];
        log.add(&ana, &echo, at(3)).unwrap();
        assert_eq!(whats(&log, &ana)[0], ("z".into(), What::Added));
        assert_ne!(whats(&log, &ana)[1].0, "a");
        // Edited elsewhere again, later.
        log.add(&ana, &echo[..1], at(30)).unwrap();
        assert_eq!(whats(&log, &ana)[0], ("a".into(), What::Edited));
    }
}
