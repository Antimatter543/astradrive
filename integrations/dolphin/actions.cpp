// SPDX-License-Identifier: GPL-3.0-or-later
// Right-click actions for files of a streamed Drive.

#include <KAbstractFileItemActionPlugin>
#include <KFileItemListProperties>
#include <KPluginFactory>

#include <QAction>
#include <QDesktopServices>
#include <QDir>
#include <QIcon>
#include <QMessageBox>
#include <QPointer>
#include <QProcess>
#include <QStandardPaths>
#include <QUrl>
#include <QUrlQuery>

#include "status.h"

class AstraDriveActions : public KAbstractFileItemActionPlugin
{
    Q_OBJECT

public:
    AstraDriveActions(QObject *parent, const QVariantList &)
        : KAbstractFileItemActionPlugin(parent)
    {
    }

    QList<QAction *> actions(const KFileItemListProperties &selection, QWidget *window) override
    {
        QStringList paths;
        int itself = 0;
        int inside = 0;
        const QList<QUrl> urls = selection.urlList();
        for (const QUrl &url : urls) {
            const QString path = url.toLocalFile();
            if (path.isEmpty() || !AstraDrive::isInside(path)) {
                return {};
            }
            const QString pinned = AstraDrive::attribute(path, "pinned");
            if (pinned.isEmpty() || AstraDrive::attribute(path, "id").isEmpty()) {
                return {}; // Not in Drive (yet).
            }
            itself += pinned == QLatin1String("itself");
            inside += pinned == QLatin1String("inside");
            paths << path;
        }
        if (paths.isEmpty()) {
            return {};
        }

        QList<QAction *> actions;
        auto *offline = new QAction(QIcon::fromTheme(QStringLiteral("emblem-astradrive-offline")), tr("Available Offline"), window);
        offline->setCheckable(true);
        offline->setChecked(itself + inside == paths.size());
        if (inside > 0) {
            // Unmarking it would change nothing: its folder keeps it.
            offline->setEnabled(false);
            offline->setText(tr("Available Offline (with its folder)"));
        }
        connect(offline, &QAction::triggered, this, [this, paths, window](bool keep) {
            run({QStringLiteral("offline"), keep ? QStringLiteral("add") : QStringLiteral("remove")}, paths, window);
        });
        actions << offline;

        if (paths.size() == 1) {
            auto *web = new QAction(QIcon::fromTheme(QStringLiteral("internet-services")), tr("Open in Google Drive"), window);
            const QString id = AstraDrive::attribute(paths.first(), "id");
            connect(web, &QAction::triggered, this, [id] {
                QUrl url(QStringLiteral("https://drive.google.com/open"));
                QUrlQuery query;
                query.addQueryItem(QStringLiteral("id"), id);
                url.setQuery(query);
                QDesktopServices::openUrl(url);
            });
            actions << web;
        }
        return actions;
    }

private:
    /// `astradrive <command> <path>` for each path, one after the other: each
    /// changes the same settings.
    void run(const QStringList &command, QStringList paths, QPointer<QWidget> window)
    {
        if (paths.isEmpty()) {
            return;
        }
        QString program = QStandardPaths::findExecutable(QStringLiteral("astradrive"));
        if (program.isEmpty()) {
            program = QDir::homePath() + QStringLiteral("/.local/bin/astradrive");
        }
        const QString path = paths.takeFirst();
        auto *process = new QProcess(this);
        const auto failed = [window, path](const QString &message) {
            QMessageBox::warning(window, tr("Google Drive"), path + QStringLiteral("\n\n") + message);
        };
        connect(process, &QProcess::errorOccurred, this, [process, failed](QProcess::ProcessError error) {
            if (error == QProcess::FailedToStart) {
                failed(process->errorString());
                process->deleteLater();
            }
        });
        connect(process, qOverload<int, QProcess::ExitStatus>(&QProcess::finished), this, [=](int code) {
            process->deleteLater();
            if (code != 0) {
                failed(QString::fromUtf8(process->readAllStandardError()).trimmed());
                return;
            }
            run(command, paths, window);
        });
        // Paths are arguments of their own, never parsed by a shell or as options.
        process->start(program, command + QStringList{QStringLiteral("--"), path});
    }
};

K_PLUGIN_CLASS_WITH_JSON(AstraDriveActions, "actions.json")

#include "actions.moc"
