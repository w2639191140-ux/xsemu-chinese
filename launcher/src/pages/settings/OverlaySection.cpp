#include "Sections.h"
#include "SettingsKit.h"

#include "app/Services.h"
#include "widgets/SegmentedControl.h"
#include "widgets/Toggle.h"

// On at start: AppSettings::overlayDefault, sent to the game as {"cmd":"overlay","on":true} when its
// control pipe connects (EmulatorController). Position, size and the metrics shown are fixed in the
// emulator (a frame-time graph in the top-left corner), so they are shown unavailable.
QWidget* SettingsSections::overlay(Services& s)
{
    const SettingsKit::Section sec = SettingsKit::makeSection(
        QStringLiteral("悬浮窗"), QStringLiteral("XSEmu Core 将悬浮窗绘制在游戏画面内，因此会出现在截图中，且不需要额外窗口。"));
    sec.caps(QStringLiteral("显示"));
    auto* on = new Toggle;
    on->setChecked(s.settings.overlayDefault());
    QObject::connect(on, &Toggle::toggled, &s.settings, &AppSettings::setOverlayDefault);
    sec.row(QStringLiteral("卡顿和性能悬浮窗"), QStringLiteral("游戏启动时显示。可在游戏中按 F3 或从游戏栏切换。"), on);
    auto* position = new SegmentedControl({QStringLiteral("左上"), QStringLiteral("右上"), QStringLiteral("左下"), QStringLiteral("右下")});
    sec.row(QStringLiteral("位置"), {}, position)->setUnavailable(QStringLiteral("XSEmu Core 将其绘制在左上角。此 XSEmu Core 版本尚不支持移动。"));
    auto* size = new SegmentedControl({QStringLiteral("小"), QStringLiteral("中等"), QStringLiteral("大")});
    size->setCurrentIndex(1);
    sec.row(QStringLiteral("大小"), {}, size)->setUnavailable();

    sec.caps(QStringLiteral("显示"));
    struct Metric {
        QString label, help;
        bool drawn;
    };
    const QList<Metric> metrics = {
        {QStringLiteral("帧时间图表"), QStringLiteral("最近 120 帧的帧时间：绿色至 60 fps，琥珀色至 30，红色更慢，并有 16.7 ms 参考线。"), true},
        {QStringLiteral("着色器卡顿"), QStringLiteral("卡顿次数以及自上次重置以来最差的一帧。"), false},
        {QStringLiteral("管线"), QStringLiteral("已缓存的管线和正在进行的编译。"), false},
        {QStringLiteral("显存和可用内存"), QStringLiteral("可用内存低于 2 GB 时变为琥珀色。"), false},
    };
    for (const Metric& m : metrics) {
        auto* t = new Toggle;
        t->setChecked(m.drawn);
        sec.row(m.label, m.help, t)->setUnavailable(m.drawn ? QStringLiteral("始终绘制。此 XSEmu Core 版本尚不支持选择悬浮窗显示内容。")
                                                            : QStringLiteral("游戏栏会显示此内容；画面内悬浮窗尚不支持。"));
    }
    QObject::connect(&s.settings, &AppSettings::changed, sec.page, [&s, on](const QString& key) {
        if (key == QLatin1String(AppSettings::Key::OverlayDefault))
            on->setChecked(s.settings.overlayDefault());
    });
    sec.finish();
    return sec.page;
}
