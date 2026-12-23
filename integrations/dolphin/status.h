// SPDX-License-Identifier: GPL-3.0-or-later
// What a streamed Drive says about a file, through its extended attributes.
#pragma once

#include <QByteArray>
#include <QElapsedTimer>
#include <QFile>
#include <QString>
#include <QStringList>

#include <sys/xattr.h>

namespace AstraDrive
{
/// Folders where a Drive is mounted. Only files inside one are asked about, so
/// browsing anything else costs nothing.
inline QStringList mountPoints()
{
    static QStringList known;
    static QElapsedTimer age;
    if (age.isValid() && age.elapsed() < 3000) {
        return known;
    }
    age.start();
    known.clear();
    QFile mounts(QStringLiteral("/proc/self/mounts"));
    if (!mounts.open(QIODevice::ReadOnly)) {
        return known;
    }
    const QList<QByteArray> lines = mounts.readAll().split('\n');
    for (const QByteArray &line : lines) {
        const QList<QByteArray> fields = line.split(' ');
        if (fields.size() < 3 || fields[2] != "fuse.astradrive") {
            continue;
        }
        QByteArray path = fields[1];
        path.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\");
        known << QFile::decodeName(path) + QLatin1Char('/');
    }
    return known;
}

inline bool isInside(const QString &path)
{
    const QStringList mounts = mountPoints();
    return std::any_of(mounts.begin(), mounts.end(), [&](const QString &mount) {
        return path.startsWith(mount);
    });
}

/// `state`, `pinned` or `id`; empty if the file has none.
inline QString attribute(const QString &path, const char *name)
{
    char value[256];
    const QByteArray full = QByteArray("user.astradrive.") + name;
    const ssize_t size = getxattr(QFile::encodeName(path).constData(), full.constData(), value, sizeof value);
    return size > 0 ? QString::fromUtf8(value, int(size)) : QString();
}
}
