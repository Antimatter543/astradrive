// SPDX-License-Identifier: GPL-3.0-or-later
// Shows in Dolphin whether each file of a streamed Drive is on this computer.

#include <KOverlayIconPlugin>

#include <QGuiApplication>
#include <QHash>
#include <QTimer>
#include <QUrl>

#include "status.h"

class AstraDriveOverlays : public KOverlayIconPlugin
{
    Q_OBJECT
    Q_PLUGIN_METADATA(IID "io.github.antimatter543.AstraDrive.overlays")

public:
    AstraDriveOverlays()
    {
        m_timer.setInterval(2000);
        connect(&m_timer, &QTimer::timeout, this, &AstraDriveOverlays::refresh);
    }

    QStringList getOverlays(const QUrl &url) override
    {
        const QString path = url.toLocalFile();
        if (path.isEmpty() || !AstraDrive::isInside(path)) {
            return {};
        }
        const QString state = AstraDrive::attribute(path, "state");
        remember(path, state);
        return icons(state);
    }

private:
    static QStringList icons(const QString &state)
    {
        static const QHash<QString, QString> names{
            {QStringLiteral("online"), QStringLiteral("emblem-astradrive-online")},
            {QStringLiteral("cached"), QStringLiteral("emblem-astradrive-cached")},
            {QStringLiteral("offline"), QStringLiteral("emblem-astradrive-offline")},
            {QStringLiteral("downloading"), QStringLiteral("emblem-astradrive-syncing")},
            {QStringLiteral("uploading"), QStringLiteral("emblem-astradrive-syncing")},
            {QStringLiteral("failed"), QStringLiteral("emblem-astradrive-failed")},
        };
        const QString name = names.value(state);
        return name.isEmpty() ? QStringList() : QStringList{name};
    }

    /// Dolphin asks once per file, so changes are looked for in the folder
    /// shown last (and the one before it, for split views).
    void remember(const QString &path, const QString &state)
    {
        const QString folder = path.left(path.lastIndexOf(QLatin1Char('/')));
        if (!m_folders.contains(folder)) {
            m_folders.prepend(folder);
            while (m_folders.size() > MaxFolders) {
                m_shown.remove(m_folders.takeLast());
            }
        }
        QHash<QString, QString> &files = m_shown[folder];
        if (files.size() < MaxFiles || files.contains(path)) {
            files.insert(path, state);
        }
        if (!m_timer.isActive()) {
            m_timer.start();
        }
    }

    void refresh()
    {
        if (QGuiApplication::applicationState() != Qt::ApplicationActive) {
            return;
        }
        for (auto files = m_shown.begin(); files != m_shown.end(); ++files) {
            for (auto file = files->begin(); file != files->end(); ++file) {
                if (!AstraDrive::isInside(file.key())) {
                    continue; // Unmounted.
                }
                const QString state = AstraDrive::attribute(file.key(), "state");
                if (state != file.value()) {
                    file.value() = state;
                    Q_EMIT overlaysChanged(QUrl::fromLocalFile(file.key()), icons(state));
                }
            }
        }
    }

    static constexpr int MaxFolders = 2;
    static constexpr int MaxFiles = 500;
    QStringList m_folders;
    QHash<QString, QHash<QString, QString>> m_shown;
    QTimer m_timer;
};

#include "overlays.moc"
