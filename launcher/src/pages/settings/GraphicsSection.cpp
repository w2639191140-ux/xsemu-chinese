#include "Sections.h"
#include "SettingsKit.h"

#include "app/Services.h"
#include "core/Format.h"
#include "core/HardwareInfo.h"
#include "core/LaunchConfig.h"
#include "widgets/SegmentedControl.h"
#include "widgets/Text.h"
#include "widgets/Toggle.h"

namespace {

// A drop-down bound to a launcher default for an xcl.toml key ("Default" leaves the title's value).
QComboBox* xclDropdown(Services& s, const QString& key, const QList<QPair<QString, QVariant>>& items, QWidget* owner, int width = 220)
{
    const QVariant stored = s.settings.xclDefault(key);
    auto* box = SettingsKit::dropdown(items, stored.isValid() ? stored : items.first().second, width);
    QObject::connect(box, &QComboBox::activated, owner, [&s, key, box] { s.settings.setXclDefault(key, box->currentData()); });
    return box;
}

}

// Theme and the in-game bar are launcher settings. display_mode, raytracing, present and
// d3d12_adapter are launcher defaults written into each title's xcl.toml at launch (LaunchConfig); the
// display mode, adapter and raytracing rows say so when the run profile or the environment sets the
// variable XSEmu reads instead.
QWidget* SettingsSections::graphics(Services& s)
{
    const SettingsKit::Section sec = SettingsKit::makeSection(
        QStringLiteral("图形"), QStringLiteral("启动器的外观以及游戏画面如何呈现到屏幕。XSEmu Core 使用 Direct3D 12 渲染。"));
    sec.caps(QStringLiteral("启动器"));
    auto* theme = new SegmentedControl({QStringLiteral("系统"), QStringLiteral("浅色"), QStringLiteral("深色")});
    theme->setCurrentIndex(int(s.settings.theme()));
    QObject::connect(theme, &SegmentedControl::currentChanged, sec.page, [&s](int i) { s.settings.setTheme(AppSettings::ThemeMode(i)); });
    sec.row(QStringLiteral("主题"), QStringLiteral("跟随 Windows 应用模式。"), theme);

    sec.caps(QStringLiteral("窗口"));
    auto* start = new SegmentedControl({QStringLiteral("窗口"), QStringLiteral("全屏")});
    sec.row(QStringLiteral("启动游戏于"), {}, start)->setUnavailable(QStringLiteral("游戏以窗口启动；F11 切换。此启动器版本尚不支持选择。"));
    auto* bar = SettingsKit::dropdown({{QStringLiteral("始终显示"), false}, {QStringLiteral("自动隐藏"), true}}, s.settings.windowGameBarAutoHide(), 160);
    QObject::connect(bar, &QComboBox::activated, sec.page, [&s, bar] { s.settings.setWindowGameBarAutoHide(bar->currentData().toBool()); });
    sec.row(QStringLiteral("窗口中的游戏栏"), QStringLiteral("该栏也是窗口的标题栏，因此默认保留。"), bar);

    sec.caps(QStringLiteral("图片"));
    auto* scaling = new SegmentedControl({QStringLiteral("黑边"), QStringLiteral("拉伸")});
    sec.row(QStringLiteral("缩放"), QStringLiteral("保持 16:9 画面并用黑色填充其余部分，或拉伸至窗口。"), scaling)
        ->setUnavailable(QStringLiteral("XSEmu Core 始终保持 16:9 并带黑边。此 XSEmu Core 版本尚不支持拉伸。"));
    auto* mode = xclDropdown(s, QStringLiteral("display_mode"),
                             {{QStringLiteral("自动"), QStringLiteral("auto")},
                              {QStringLiteral("此显示器"), QStringLiteral("host")},
                              {QStringLiteral("1920×1080 · 60 Hz"), QStringLiteral("1920x1080@60")},
                              {QStringLiteral("2560×1440 · 60 Hz"), QStringLiteral("2560x1440@60")},
                              {QStringLiteral("3840×2160 · 60 Hz"), QStringLiteral("3840x2160@60")},
                              {QStringLiteral("1920×1080 · 120 Hz"), QStringLiteral("1920x1080@120")},
                              {QStringLiteral("2560×1440 · 120 Hz"), QStringLiteral("2560x1440@120")}},
                             sec.page);
    SettingsKit::Row* modeRow = sec.row(QStringLiteral("显示模式"),
                                        QStringLiteral("游戏被告知的输出模式。自动：Series S 为 1280×720 60 Hz，Series X 为此显示器。"), mode);

    sec.caps(QStringLiteral("呈现"));
    auto* lowLatency = new Toggle;
    sec.row(QStringLiteral("低延迟呈现"), QStringLiteral("一次只处理一帧。降低输入延迟，略微牺牲帧率。"), lowLatency)->setUnavailable();
    auto* present = new Toggle;
    const QVariant presentValue = s.settings.xclDefault(QStringLiteral("present"));
    present->setChecked(!presentValue.isValid() || presentValue.toString() != QLatin1String("off"));
    QObject::connect(present, &Toggle::toggled, sec.page, [&s](bool on) { s.settings.setXclDefault(QStringLiteral("present"), on ? QStringLiteral("auto") : QStringLiteral("off")); });
    sec.row(QStringLiteral("显示游戏画面"), QStringLiteral("关闭会在不显示画面的情况下运行游戏，用于测试。"), present);

    sec.caps(QStringLiteral("GPU"));
    auto* gpu = SettingsKit::status({}, Theme::Role::Text);
    gpu->setWordWrap(true);
    SettingsKit::Row* gpuRow = sec.row(QStringLiteral("显卡"), {}, gpu);
    QList<QPair<QString, QVariant>> adapters{{QStringLiteral("自动（高性能 GPU）"), QStringLiteral("auto")},
                                             {QStringLiteral("WARP（软件渲染，非常慢）"), QStringLiteral("warp")}};
    const QVariant storedAdapter = s.settings.xclDefault(QStringLiteral("d3d12_adapter"));
    if (storedAdapter.isValid() && std::none_of(adapters.cbegin(), adapters.cend(), [&](const auto& a) { return a.second == storedAdapter; }))
        adapters.append({storedAdapter.toString(), storedAdapter});
    auto* adapter = xclDropdown(s, QStringLiteral("d3d12_adapter"), adapters, sec.page, 260);
    SettingsKit::Row* adapterRow = sec.row(QStringLiteral("D3D12 adapter"), QStringLiteral("XSEmu Core 渲染所用的 GPU。"), adapter);
    // the hardware is read in the background when the launcher starts; fill it in when it lands
    const auto showHardware = [&s, gpu, gpuRow, adapter] {
        const HardwareInfo& hw = s.hardware.info();
        const QString vram = hw.dedicatedVramBytes > 0 ? QStringLiteral(" · %1 显存").arg(Format::gigabytes(qint64(hw.dedicatedVramBytes), 0)) : QString();
        gpu->setText(s.hardware.ready() ? hw.gpuNameOrUnknown() + vram : s.hardware.gpuLabel());
        gpuRow->setHelp(hw.totalRamBytes > 0 ? QStringLiteral("Windows 报告的此电脑信息。内存：%1。").arg(Format::gigabytes(qint64(hw.totalRamBytes), 0))
                                             : QStringLiteral("Windows 报告的此电脑信息。"));
        if (!hw.gpuName.isEmpty() && adapter->findData(hw.gpuName) < 0)
            adapter->insertItem(1, hw.gpuName, hw.gpuName);
    };
    showHardware();
    QObject::connect(&s.hardware, &HardwareMonitor::changed, sec.page, showHardware);
    auto* rt = xclDropdown(s, QStringLiteral("raytracing"),
                           {{QStringLiteral("自动（此 GPU）"), QStringLiteral("auto")},
                            {QStringLiteral("Tier 1.1"), QStringLiteral("tier1_1")},
                            {QStringLiteral("Tier 1.0"), QStringLiteral("tier1_0")},
                            {QStringLiteral("关闭"), QStringLiteral("off")}},
                           sec.page, 180);
    SettingsKit::Row* rtRow = sec.row(QStringLiteral("光线追踪"), QStringLiteral("游戏被告知的 GPU 光追等级。"), rt);
    // XSEmu reads these variables over xcl.toml: a run profile or environment that sets one wins
    const QList<QPair<SettingsKit::Row*, QString>> overridable{
        {modeRow, QStringLiteral("XCL_DISPLAY_MODE")}, {adapterRow, QStringLiteral("XCL_ADAPTER")}, {rtRow, QStringLiteral("XCL_RAYTRACING")}};
    const auto followOverrides = [&s, overridable] {
        for (const auto& [row, variable] : overridable) {
            if (const QString why = LaunchConfig::environmentOverride(s.settings, variable); why.isEmpty())
                row->setAvailable();
            else
                row->setUnavailable(why);
        }
    };
    followOverrides();

    QObject::connect(&s.settings, &AppSettings::changed, sec.page, [&s, theme, bar, followOverrides](const QString& key) {
        if (key == QLatin1String(AppSettings::Key::Theme))
            theme->setCurrentIndex(int(s.settings.theme()));
        else if (key == QLatin1String(AppSettings::Key::WindowGameBarAutoHide))
            bar->setCurrentIndex(s.settings.windowGameBarAutoHide() ? 1 : 0);
        else if (key == QLatin1String(AppSettings::Key::RunProfile))
            followOverrides();
    });
    sec.finish();
    return sec.page;
}
