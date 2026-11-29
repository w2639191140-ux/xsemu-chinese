#include "Sections.h"
#include "SettingsKit.h"

#include "app/Services.h"
#include "core/Paths.h"
#include "core/UpdateService.h"
#include "widgets/Button.h"
#include "widgets/InfoNote.h"
#include "widgets/Text.h"
#include "widgets/Toggle.h"

#include <QDir>
#include <QHBoxLayout>
#include <QPointer>

// Updates: XSEmu Launcher and XSEmu Core, separately, from the releases of zortos293/XSEmu
// (UpdateService). The switch is honoured by the startup check; Check now asks anyway.
QWidget* SettingsSections::updates(Services& s)
{
    const SettingsKit::Section sec = SettingsKit::makeSection(
        QStringLiteral("更新"),
        QStringLiteral("启动器和 XSEmu Core 分别更新，均来自此项目的 GitHub 发行版。"));

    sec.caps(QStringLiteral("XSEmu Launcher"));
    auto* launcher = SettingsKit::status({});
    auto* check = new Button(QStringLiteral("立即检查"), Button::Variant::Secondary, Button::Size::Small, QStringLiteral("refresh"));
    check->setObjectName(QStringLiteral("checkForUpdates"));
    SettingsKit::Row* launcherRow = sec.row(QStringLiteral("此版本"), {}, launcher);
    launcherRow->addControl(check);
    auto* updateLauncher = new Button(QStringLiteral("更新启动器"), Button::Variant::Primary, Button::Size::Small, QStringLiteral("download"));
    updateLauncher->setObjectName(QStringLiteral("updateLauncher"));
    sec.row(QStringLiteral("启动器更新"), QStringLiteral("替换启动器自身的文件，然后重新启动。必须先停止游戏或预热。"), updateLauncher);

    sec.caps(QStringLiteral("XSEmu Core"));
    auto* core = SettingsKit::status({});
    SettingsKit::Row* coreRow = sec.row(QStringLiteral("模拟器"), QStringLiteral("启动器运行的模拟器，位于其自身的 core 文件夹中。"), core);
    coreRow->helpLabel()->setTextInteractionFlags(Qt::TextSelectableByMouse);
    auto* updateCore = new Button(QStringLiteral("更新 XSEmu Core"), Button::Variant::Primary, Button::Size::Small, QStringLiteral("download"));
    updateCore->setObjectName(QStringLiteral("updateCore"));
    auto* restore = new Button(QStringLiteral("还原上一个版本"), Button::Variant::Secondary, Button::Size::Small);
    restore->setObjectName(QStringLiteral("restoreCore"));
    SettingsKit::Row* coreUpdateRow = sec.row(QStringLiteral("Core 更新"), QStringLiteral("Replaces only XSEmu.exe in the launcher's core folder. The previous copy is kept until the new one starts."), updateCore);
    coreUpdateRow->addControl(restore);
    auto* note = new InfoNote({}, Theme::Tone::Neutral);
    sec.add(note, 16);

    sec.caps(QStringLiteral("检查中"));
    auto* automatic = new Toggle;
    automatic->setChecked(s.settings.checkForUpdates());
    QObject::connect(automatic, &Toggle::toggled, &s.settings, &AppSettings::setCheckForUpdates);
    sec.row(QStringLiteral("自动检查更新"),
            QStringLiteral("启动器启动几秒后向 GitHub 查询最新版本。未经你确认，绝不会自动安装更新。"),
            automatic);
    auto* prereleases = new Toggle;
    prereleases->setChecked(s.settings.prereleaseUpdates());
    QObject::connect(prereleases, &Toggle::toggled, &s.settings, &AppSettings::setPrereleaseUpdates);
    sec.row(QStringLiteral("包含预发布版本"),
            QStringLiteral("测试版本以预发布形式发布（0.1.0-pre.2）。关闭后此启动器只使用正式版本。"),
            prereleases);
    auto* checked = SettingsKit::status({});
    sec.row(QStringLiteral("上次检查"), {}, checked);

    const auto sync = [&s, launcher, core, coreRow, checked, check, updateLauncher, updateCore, restore, note, automatic, prereleases] {
        s.updates.refresh();
        const UpdateService::Status st = s.updates.status();
        const bool busy = st.busy();
        if (st.launcherUpdate)
            launcher->setText(QStringLiteral("%1 · 有 %2 可用").arg(st.launcherVersion, st.release.launcher.version));
        else
            launcher->setText(st.launcherVersion);
        launcher->setRole(st.launcherUpdate ? Theme::Role::AccentText : Theme::Role::Text2);

        QStringList lines{QDir::toNativeSeparators(st.corePath)};
        if (st.installedCore.isEmpty())
            lines << QStringLiteral("其版本尚不清楚。");
        else
            lines << QStringLiteral("XSEmu Core %1").arg(st.installedCore);
        if (!st.coreBundled)
            lines << QStringLiteral("设置为启动器 core 文件夹之外的文件，因此 Core 更新已关闭。");
        if (st.coreUpdate && !st.coreBundled)
            lines << QStringLiteral("XSEmu Core %1 可通过启动器更新获取。").arg(st.release.core.version);
        coreRow->setHelp(lines.join(QLatin1Char('\n')));
        core->setText(st.coreUpdate ? QStringLiteral("%1 · 有 %2 可用").arg(st.installedCore.isEmpty() ? QStringLiteral("unknown") : st.installedCore,
                                                                          st.release.core.version)
                                    : (st.installedCore.isEmpty() ? QStringLiteral("版本未知") : st.installedCore));
        core->setRole(st.coreUpdate ? Theme::Role::AccentText : Theme::Role::Text2);

        checked->setText(st.checkedAt.isValid() ? st.checkedAt.toLocalTime().toString(QStringLiteral("d MMM yyyy, HH:mm")) : QStringLiteral("从不"));
        check->setEnabled(!busy);
        updateLauncher->setEnabled(s.updates.canInstall(UpdateService::Part::Launcher));
        updateCore->setEnabled(s.updates.canInstall(UpdateService::Part::Core));
        restore->setEnabled(st.corePreviousKept && !busy && s.gate.isFree());

        QString message = st.message;
        if (st.error.isEmpty() && message.isEmpty())
            message = QStringLiteral("启动器启动几秒后会检查更新。");
        if (st.busy() && st.total > 0 && st.done >= 0)
            message += QStringLiteral(" %1%").arg(qRound(100.0 * double(st.done) / double(st.total)));
        note->setText(message);
        note->setTone(st.error.isEmpty() ? (st.updateAvailable() ? Theme::Tone::Accent : Theme::Tone::Neutral) : Theme::Tone::Danger);
        automatic->setChecked(s.settings.checkForUpdates());
        prereleases->setChecked(s.settings.prereleaseUpdates());
    };
    sync();

    QObject::connect(&s.updates, &UpdateService::changed, sec.page, sync);
    QObject::connect(&s.gate, &ProcessGate::changed, sec.page, sync);
    QObject::connect(&s.settings, &AppSettings::changed, sec.page, [sync](const QString& key) {
        if (key == QLatin1String(AppSettings::Key::EmulatorPath) || key == QLatin1String(AppSettings::Key::CheckForUpdates)
            || key == QLatin1String(AppSettings::Key::PrereleaseUpdates))
            sync();
    });
    QObject::connect(check, &Button::clicked, check, [&s] { s.updates.check(true); });
    QObject::connect(updateLauncher, &Button::clicked, updateLauncher, [&s] { s.updates.install(UpdateService::Part::Launcher); });
    QObject::connect(updateCore, &Button::clicked, updateCore, [&s] { s.updates.install(UpdateService::Part::Core); });
    QObject::connect(restore, &Button::clicked, restore, [&s, note] {
        QString error;
        if (s.updates.restorePreviousCore(&error))
            note->setText(error.isEmpty() ? QStringLiteral("先前的 XSEmu Core 已恢复。") : error);
        else
            note->setText(error);
    });
    SettingsKit::onShow(sec.page, sync);

    sec.finish();
    return sec.page;
}
