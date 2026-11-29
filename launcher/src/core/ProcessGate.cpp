#include "ProcessGate.h"

#include "ProcessTree.h"

#include <QCoreApplication>
#include <QDir>
#include <QFileInfo>
#include <QPointer>
#include <QThreadPool>

ProcessGate::External ProcessGate::externalFor(const QString& marker, bool includeRunners)
{
    External e;
    e.processes = runningEmulatorProcesses(QCoreApplication::applicationPid(), includeRunners);
#ifdef XSEMU_DEV_BUSY_MARKER
    if (!marker.isEmpty() && QFileInfo::exists(marker))
        e.marker = marker;
#else
    Q_UNUSED(marker)
#endif
    return e;
}

ProcessGate::ProcessGate(QObject* parent)
    : QObject(parent)
{
    m_poll.setInterval(2000);
    connect(&m_poll, &QTimer::timeout, this, &ProcessGate::poll);
    m_poll.start();
    poll();
}

void ProcessGate::poll()
{
    if (m_polling)
        return;
    m_polling = true;
    const QPointer<ProcessGate> self = this;
    QThreadPool::globalInstance()->start([self, marker = m_marker] {
        const External seen = externalFor(marker);
        QMetaObject::invokeMethod(qApp, [self, marker, seen] {
            if (!self)
                return;
            self->m_polling = false;
            if (marker != self->m_marker) {
                self->poll();
                return;
            }
            const bool differs = seen.reason() != self->m_external.reason();
            self->m_external = seen;
            if (differs)
                emit self->changed();
        });
    });
}

QString ProcessGate::External::reason() const
{
    if (!processes.isEmpty())
        return QStringLiteral("模拟器忙碌：%1 正在运行。一次只能运行一个模拟器。").arg(processes.join(QStringLiteral(", ")));
#ifdef XSEMU_DEV_BUSY_MARKER
    if (!marker.isEmpty())
        return QStringLiteral("模拟器忙碌：%1 存在，说明另一个任务占用了模拟器。").arg(QDir::toNativeSeparators(marker));
#endif
    return {};
}

ProcessGate::External ProcessGate::external() const
{
    return externalFor(m_marker);
}

void ProcessGate::setBusyMarker(const QString& path)
{
#ifdef XSEMU_DEV_BUSY_MARKER
    if (path == m_marker)
        return;
    m_marker = path;
    poll();
    emit changed();
#else
    Q_UNUSED(path)
#endif
}

bool ProcessGate::acquire(Owner owner, const QString& title, std::function<void()> stop)
{
    if (m_owner != Owner::None || owner == Owner::None)
        return false;
    m_owner = owner;
    m_title = title;
    m_paused = false;
    m_stop = std::move(stop);
    emit changed();
    return true;
}

void ProcessGate::release(Owner owner)
{
    if (m_owner != owner)
        return;
    m_owner = Owner::None;
    m_title.clear();
    m_paused = false;
    m_stop = nullptr;
    emit changed();
}

void ProcessGate::setPaused(bool paused)
{
    if (m_paused == paused)
        return;
    m_paused = paused;
    emit changed();
}

QString ProcessGate::blockedReason(Action action) const
{
    const QString what = m_title.isEmpty() ? QStringLiteral("一个游戏") : m_title;
    switch (m_owner) {
    case Owner::None:
        return {};
    case Owner::Game: {
        const QString state = m_paused ? QStringLiteral("已暂停") : QStringLiteral("正在运行");
        if (action == Action::StartWarmup)
            return QStringLiteral("%1 %2。请先停止它再预热着色器，因为 XSEmu Core 一次只运行一个进程。").arg(what, state);
        return QStringLiteral("%1 %2。请先停止它再游玩其他游戏，因为 XSEmu Core 一次只运行一个进程。").arg(what, state);
    }
    case Owner::Warmup:
        if (action == Action::StartWarmup)
            return QStringLiteral("预热已在进行中。");
        return QStringLiteral("着色器预热正在进行。请取消或等待其完成，因为 XSEmu Core 一次只运行一个进程。");
    case Owner::Update:
        return QStringLiteral("%1 正在运行。请等待其完成或停止它，因为它会替换游戏的启动文件。").arg(what);
    case Owner::Saves:
        return QStringLiteral("启动器正在处理存档。请等待其完成。");
    }
    return {};
}

QString ProcessGate::stopActionLabel() const
{
    switch (m_owner) {
    case Owner::Game: return QStringLiteral("停止游戏");
    case Owner::Warmup: return QStringLiteral("取消预热");
    case Owner::Update: return QStringLiteral("停止更新");
    case Owner::Saves:
    case Owner::None: break;
    }
    return {};
}

void ProcessGate::stopOwner()
{
    if (m_stop)
        m_stop();
}
