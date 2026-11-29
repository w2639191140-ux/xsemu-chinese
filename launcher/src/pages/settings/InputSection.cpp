#include "Sections.h"
#include "SettingsKit.h"

#include "app/Services.h"
#include "core/LaunchConfig.h"
#include "widgets/SegmentedControl.h"
#include "widgets/Text.h"
#include "widgets/Toggle.h"

#include <QTimer>

#ifdef Q_OS_WIN
#include <windows.h>
#endif

namespace {

#ifdef Q_OS_WIN
// The XInput slots with a controller in them (XSEmu reads the first one, hle/gameinput.rs). Empty
// when xinput1_4.dll is missing.
QList<int> connectedControllers()
{
    QList<int> pads;
    using GetState = DWORD(WINAPI*)(DWORD, void*);
    static const GetState getState = [] {
        HMODULE h = LoadLibraryW(L"xinput1_4.dll");
        return h ? reinterpret_cast<GetState>(reinterpret_cast<void*>(GetProcAddress(h, "XInputGetState"))) : nullptr;
    }();
    if (!getState)
        return pads;
    for (DWORD i = 0; i < 4; ++i) {
        unsigned char state[16] = {};
        if (getState(i, state) == ERROR_SUCCESS)
            pads << int(i) + 1;
    }
    return pads;
}
#endif

const QList<double> kSensitivities{0.5, 0.75, 1.0, 1.5, 2.0, 3.0};

}

// keyboard_mouse and mouse_sensitivity: launcher defaults written into each title's xcl.toml at launch
// (LaunchConfig). The keys are the in-game shortcuts the emulator forwards ({"ev":"key"}) and the
// in-game view handles.
QWidget* SettingsSections::input(Services& s)
{
    const SettingsKit::Section sec = SettingsKit::makeSection(
        QStringLiteral("输入"), QStringLiteral("键盘、鼠标和手柄。全屏时 Esc 退出全屏；窗口模式下 Esc 发送给游戏。"));
    sec.caps(QStringLiteral("启动器密钥"));
    sec.row(QStringLiteral("暂停并打开菜单"), {}, SettingsKit::keyCap(QStringLiteral("F1")));
    sec.row(QStringLiteral("性能悬浮窗"), {}, SettingsKit::keyCap(QStringLiteral("F3")));
    sec.row(QStringLiteral("全屏"), {}, SettingsKit::keyCap(QStringLiteral("F11")));
    sec.row(QStringLiteral("退出全屏"), QStringLiteral("在窗口中，Esc 键发送给游戏。"), SettingsKit::keyCap(QStringLiteral("Esc")));

    sec.caps(QStringLiteral("手柄"));
    auto* pad = SettingsKit::status({});
    SettingsKit::Row* padRow = sec.row(QStringLiteral("手柄"), {}, pad);
    const auto pollPads = [pad, padRow] {
#ifdef Q_OS_WIN
        const QList<int> pads = connectedControllers();
        pad->setText(pads.isEmpty() ? QStringLiteral("未连接") : QStringLiteral("已连接"));
        pad->setRole(pads.isEmpty() ? Theme::Role::Text3 : Theme::Role::Success);
        padRow->setHelp(pads.isEmpty() ? QStringLiteral("连接 Xbox 或其他 XInput 手柄。XSEmu Core 会将第一个手柄作为主机手柄。")
                                        : QStringLiteral("通过 XInput 连接，槽位 %1。用作主机的第一个手柄。").arg(pads.first()));
#else
        pad->setText(QStringLiteral("仅 Windows"));
        pad->setRole(Theme::Role::Text3);
        padRow->setHelp(QStringLiteral("XSEmu Core 将电脑的第一个 XInput 手柄作为主机手柄。"));
#endif
    };
    pollPads();
    auto* timer = new QTimer(sec.page);
    timer->setInterval(2000);
    QObject::connect(timer, &QTimer::timeout, sec.page, pollPads);
    timer->start();

    auto* kbm = new Toggle;
    const auto kbmValue = [&s] { return LaunchConfig::typed(QStringLiteral("keyboard_mouse"), s.settings.xclDefault(QStringLiteral("keyboard_mouse"))); };
    kbm->setChecked(kbmValue().isValid() ? kbmValue().toBool() : true);
    QObject::connect(kbm, &Toggle::toggled, sec.page, [&s](bool on) { s.settings.setXclDefault(QStringLiteral("keyboard_mouse"), on); });
    sec.row(QStringLiteral("用键盘鼠标模拟手柄"),
            QStringLiteral("WASD 控制左摇杆，鼠标控制右摇杆，鼠标按钮控制扳机，滚轮控制肩键。开启时 XSEmu Core 会将光标限制在游戏窗口内。"),
            kbm);

    QStringList labels;
    for (double v : kSensitivities)
        labels << QStringLiteral("%1×").arg(v, 0, 'g', 3);
    auto* sens = new SegmentedControl(labels);
    const QVariant stored = LaunchConfig::typed(QStringLiteral("mouse_sensitivity"), s.settings.xclDefault(QStringLiteral("mouse_sensitivity")));
    const int at = kSensitivities.indexOf(stored.isValid() ? stored.toDouble() : 1.0);
    sens->setCurrentIndex(at >= 0 ? int(at) : 2);
    QObject::connect(sens, &SegmentedControl::currentChanged, sec.page, [&s](int i) {
        s.settings.setXclDefault(QStringLiteral("mouse_sensitivity"), kSensitivities.value(i, 1.0));
    });
    sec.row(QStringLiteral("鼠标灵敏度"), QStringLiteral("1× is full right-stick deflection at 4,000 mouse counts a second."), sens);

    sec.caps(QStringLiteral("焦点"));
    auto* pauseOnFocus = new Toggle;
    sec.row(QStringLiteral("XSEmu Core 失去焦点时暂停"), QStringLiteral("切换窗口时停止游戏。"), pauseOnFocus)
        ->setUnavailable(QStringLiteral("此启动器版本尚不支持。"));
    sec.finish();
    return sec.page;
}
