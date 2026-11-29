#include "Sections.h"
#include "SettingsKit.h"

#include "app/Services.h"
#include "core/Format.h"
#include "core/LaunchConfig.h"
#include "core/Paths.h"
#include "core/ShaderCacheInfo.h"
#include "widgets/Button.h"
#include "widgets/Dialog.h"
#include "widgets/InfoNote.h"
#include "widgets/Text.h"
#include "widgets/Toggle.h"

#include <QDesktopServices>
#include <QDir>
#include <QCoreApplication>
#include <QFileDialog>
#include <QHBoxLayout>
#include <QPointer>
#include <QThreadPool>
#include <QUrl>
#include <QVBoxLayout>

namespace {

// A folder the cache may move to: empty, or one that already holds the emulator's cache folders.
bool isShaderCacheFolder(const QDir& dir)
{
    if (!dir.exists())
        return false;
    if (dir.isRoot() || QDir::cleanPath(dir.absolutePath()) == QDir::cleanPath(QDir::homePath()))
        return false;
    if (dir.isEmpty(QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden))
        return true;
    for (const char* sub : {"pipelines", "driver", "translated"}) {
        if (QFileInfo(dir.filePath(QLatin1String(sub))).isDir())
            return true;
    }
    return false;
}

}

// Warm-up when the translator changes: XSEmu reports no translator id to the launcher (it is a
// build-time constant, XCL_TRANSLATOR_SOURCE_ID), so it is shown unavailable. Giant compiles: no knob
// (the admission rule is shown instead). Cache folder: XCL_DXIL_CACHE (LaunchConfig). Clear: deletes
// the emulator's own entries in it after the confirm dialog (ShaderCacheInfo::clear) and names the rest.
QWidget* SettingsSections::shaders(Services& s)
{
    const SettingsKit::Section sec = SettingsKit::makeSection(
        QStringLiteral("着色器"), QStringLiteral("XSEmu Core 将主机着色器转换为 DXIL 并保留结果，因此每个着色器只编译一次。"));
    sec.caps(QStringLiteral("预热"));
    auto* onChange = new Toggle;
    sec.row(QStringLiteral("转换器更改时预热"),
            QStringLiteral("XSEmu Core 更新后，在启动前执行阻塞式预热。无变化时跳过。"), onChange)
        ->setUnavailable(QStringLiteral("XSEmu Core 尚不向启动器报告其转换器版本。"));
    sec.row(QStringLiteral("内存底线"), QStringLiteral("在预热和游戏中，可用内存低于此值时编译会等待。"),
            SettingsKit::status(QStringLiteral("1 GB 可用"), Theme::Role::Text));
    sec.add(new InfoNote(QStringLiteral("XSEmu Core 按需使用内存。当预估峰值能放入可用内存减去 1 GB 底线时，编译即开始，否则在队列中等待内存释放。超大型编译没有固定限制。")), 12);

    sec.caps(QStringLiteral("缓存"));
    auto* pathRow = new QWidget;
    auto* ph = new QHBoxLayout(pathRow);
    ph->setContentsMargins(0, 12, 0, 12);
    ph->setSpacing(8);
    auto* path = new SettingsKit::PathField;
    auto* change = new Button(QStringLiteral("更改..."), Button::Variant::Secondary, Button::Size::Small);
    auto* reset = new Button(QStringLiteral("使用默认"), Button::Variant::Ghost, Button::Size::Small);
    ph->addWidget(path, 1);
    ph->addWidget(reset);
    ph->addWidget(change);
    sec.add(pathRow);
    auto* pathNote = new Label({}, Label::Style::Caption, Theme::Role::Text3);
    pathNote->setWordWrap(true);
    sec.add(pathNote);

    auto* size = new Label({}, Label::Style::SmallStrong);
    auto* open = new Button(QStringLiteral("打开文件夹"), Button::Variant::Secondary, Button::Size::Small);
    auto* clear = new Button(QStringLiteral("清除缓存..."), Button::Variant::DangerSecondary, Button::Size::Small);
    clear->setObjectName(QStringLiteral("clearShaderCache"));
    SettingsKit::Row* sizeRow = sec.row(QStringLiteral("缓存大小"));
    sizeRow->addControl(size);
    sizeRow->addControl(open);
    sizeRow->addControl(clear);

    const QPointer<QWidget> page = sec.page;
    const auto refresh = [&s, path, pathNote, change, reset, size, sizeRow, clear] {
        const ShaderCacheInfo& info = s.shaderCache.snapshot();
        const QString dir = Paths::dxilCacheDir();
        path->setPath(dir);
        const bool fromEnv = LaunchConfig::shaderCacheDirFromEnvironment();
        change->setEnabled(!fromEnv);
        reset->setVisible(!fromEnv && !s.settings.shaderCacheDirOverride().isEmpty());
        pathNote->setText(fromEnv ? QStringLiteral("由环境中的 XCL_DXIL_CACHE 设置。") : QString());
        pathNote->setVisible(fromEnv);
        if (!s.shaderCache.hasSnapshot() || info.dxilDir != dir) {
            sizeRow->setHelp(QStringLiteral("正在读取缓存..."));
            size->setText(QStringLiteral("测量中..."));
            clear->setEnabled(false);
            return;
        }
        const QString pipelines = info.pipelines < 0 ? QStringLiteral("尚未记录管线")
                                                     : QStringLiteral("已记录 %1 条管线").arg(Format::count(info.pipelines));
        const QString blobs = info.blobs < 0 ? QString() : QStringLiteral("，%1 个驱动 blob").arg(Format::count(info.blobs));
        sizeRow->setHelp(pipelines + blobs + QStringLiteral("，由你所有游戏共享。"));
        size->setText(info.exists ? Format::bytes(info.totalBytes) : QStringLiteral("空"));
        const QString blocked = s.gate.isFree() ? QString() : s.gate.blockedReason(ProcessGate::Action::StartWarmup);
        clear->setEnabled(info.exists && blocked.isEmpty());
        clear->setToolTip(blocked);
    };
    refresh();

    QObject::connect(open, &Button::clicked, sec.page, [] {
        const QString dir = Paths::dxilCacheDir();
        QDir().mkpath(dir);
        QDesktopServices::openUrl(QUrl::fromLocalFile(dir));
    });
    QObject::connect(change, &Button::clicked, sec.page, [&s, page, pathNote] {
        const QString dir = QFileDialog::getExistingDirectory(page->window(), QStringLiteral("选择着色器缓存文件夹"));
        if (dir.isEmpty())
            return;
        if (!isShaderCacheFolder(QDir(dir))) {
            pathNote->setText(QStringLiteral("选择空文件夹或现有的 XSEmu Core 着色器缓存。"));
            pathNote->show();
            return;
        }
        s.settings.setShaderCacheDirOverride(dir);
    });
    QObject::connect(reset, &Button::clicked, sec.page, [&s] { s.settings.setShaderCacheDirOverride({}); });
    QObject::connect(clear, &Button::clicked, sec.page, [&s, page] {
        const ShaderCacheInfo& info = s.shaderCache.snapshot();
        auto* d = new Dialog(page->window(), 460);
        d->setIcon(QStringLiteral("trash"), int(Theme::Tone::Danger));
        d->setTitle(QStringLiteral("清除着色器缓存？"));
        const QString what = info.pipelines > 0 ? QStringLiteral("%1 条管线").arg(Format::count(info.pipelines)) : QStringLiteral("每一个已编译的着色器");
        const QString amount = info.totalBytes >= 0 ? QStringLiteral(" (%1)").arg(Format::bytes(info.totalBytes)) : QString();
        auto* text = new Label(QStringLiteral("这会删除你所有游戏的 %1%2。每个游戏下次运行时都会卡顿，直到你再次预热。").arg(what, amount),
                               Label::Style::Body, Theme::Role::Text2);
        text->setWordWrap(true);
        d->body()->addWidget(text);
        auto* driver = new Label(QStringLiteral("不会触碰显卡驱动自身的缓存。"), Label::Style::Small, Theme::Role::Text3);
        driver->setWordWrap(true);
        d->body()->addWidget(driver);
        auto* cancel = new Button(QStringLiteral("取消"), Button::Variant::Secondary, Button::Size::Large);
        auto* confirm = new Button(QStringLiteral("清除缓存"), Button::Variant::Danger, Button::Size::Large);
        d->addButton(cancel);
        d->addButton(confirm);
        QObject::connect(cancel, &Button::clicked, d, &Dialog::dismiss);
        QObject::connect(confirm, &Button::clicked, d, [&s, d, driver, confirm, cancel] {
            QString error;
            if (!s.gate.isFree())
                error = s.gate.blockedReason(ProcessGate::Action::StartWarmup);
            else if (const ProcessGate::External other = s.gate.external(); other.busy())
                error = other.reason();
            if (!error.isEmpty()) {
                driver->setText(error);
                driver->setRole(Theme::Role::Danger);
                return;
            }
            // deleting a large cache takes a while, so it runs off the UI thread
            confirm->setEnabled(false);
            cancel->setEnabled(false);
            confirm->setText(QStringLiteral("正在清除..."));
            const QPointer<Dialog> dialog = d;
            const QPointer<ShaderCacheMonitor> monitor = &s.shaderCache;
            const QString dir = Paths::dxilCacheDir();
            QThreadPool::globalInstance()->start([dialog, monitor, dir, driver, confirm, cancel] {
                const ShaderCacheInfo::Cleared cleared = ShaderCacheInfo::clear(dir);
                QMetaObject::invokeMethod(qApp, [dialog, monitor, cleared, driver, confirm, cancel] {
                    if (monitor)
                        monitor->refresh();
                    if (!dialog)
                        return;
                    cancel->setEnabled(true);
                    if (!cleared.error.isEmpty()) {
                        driver->setText(cleared.error);
                        driver->setRole(Theme::Role::Danger);
                        confirm->setText(QStringLiteral("清除缓存"));
                        confirm->setEnabled(true);
                        return;
                    }
                    if (!cleared.kept.isEmpty()) {
                        driver->setText(QStringLiteral("已清除。这些不是 XSEmu Core 的缓存，因此已保留：%1。").arg(cleared.kept.join(QStringLiteral(", "))));
                        driver->setRole(Theme::Role::Text2);
                        confirm->hide();
                        cancel->setText(QStringLiteral("关闭"));
                        return;
                    }
                    dialog->dismiss();
                });
            });
        });
        d->open();
    });
    QObject::connect(&s.settings, &AppSettings::changed, sec.page, [refresh](const QString& key) {
        if (key == QLatin1String(AppSettings::Key::ShaderCacheDir) || key == QLatin1String(AppSettings::Key::RecentWarmups))
            refresh();
    });
    QObject::connect(&s.gate, &ProcessGate::changed, sec.page, refresh);
    QObject::connect(&s.shaderCache, &ShaderCacheMonitor::changed, sec.page, refresh);
    SettingsKit::onShow(sec.page, [&s] { s.shaderCache.refreshIfStale(); });
    sec.finish();
    return sec.page;
}
