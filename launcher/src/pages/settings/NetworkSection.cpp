#include "Sections.h"
#include "SettingsKit.h"

#include "app/Services.h"
#include "widgets/InfoNote.h"
#include "widgets/Text.h"
#include "widgets/Toggle.h"

// Offline: XCL_NETWORK=0. Store behaviour: XCL_STORE=offline-error, or unset (the store API is
// refused as unavailable). Both go into the game's environment at launch (LaunchConfig).
QWidget* SettingsSections::network(Services& s)
{
    const SettingsKit::Section sec = SettingsKit::makeSection(
        QStringLiteral("网络"), QStringLiteral("XSEmu Core 默认离线运行。游戏无法访问 Xbox 服务。"));
    sec.caps(QStringLiteral("连接"));
    auto* offline = new Toggle;
    offline->setChecked(s.settings.offline());
    QObject::connect(offline, &Toggle::toggled, &s.settings, &AppSettings::setOffline);
    sec.row(QStringLiteral("离线模式"),
            QStringLiteral("阻止游戏的所有网络访问。联机匹配、云存档和遥测会像离线主机上一样失败。"),
            offline);

    sec.caps(QStringLiteral("商店"));
    auto* behaviour = SettingsKit::dropdown({{QStringLiteral("离线错误"), true}, {QStringLiteral("不可用"), false}}, s.settings.storeOfflineError());
    sec.row(QStringLiteral("商店行为"), QStringLiteral("离线时商店和许可证查询的响应方式。"), behaviour);
    auto* context = SettingsKit::status({});
    SettingsKit::Row* contextRow = sec.row(QStringLiteral("商店上下文"), {}, context);
    auto* queries = SettingsKit::status({});
    SettingsKit::Row* queriesRow = sec.row(QStringLiteral("商店查询"), {}, queries);
    const auto sync = [&s, context, contextRow, queries, queriesRow, offline, behaviour] {
        const bool error = s.settings.storeOfflineError();
        offline->setChecked(s.settings.offline());
        behaviour->setCurrentIndex(error ? 0 : 1);
        context->setText(error ? QStringLiteral("成功") : QStringLiteral("已拒绝"));
        context->setRole(error ? Theme::Role::Success : Theme::Role::Text2);
        contextRow->setHelp(error ? QStringLiteral("正常打开，以便游戏检查权益。")
                                  : QStringLiteral("商店 API 被拒绝，如同主机没有商店一样。"));
        queries->setText(error ? QStringLiteral("网络错误") : QStringLiteral("已拒绝"));
        queriesRow->setHelp(error ? QStringLiteral("每次查询都返回商店网络错误。")
                                  : QStringLiteral("游戏完全看不到商店。"));
    };
    sync();
    QObject::connect(behaviour, &QComboBox::activated, sec.page, [&s, behaviour] { s.settings.setStoreOfflineError(behaviour->currentData().toBool()); });
    QObject::connect(&s.settings, &AppSettings::changed, sec.page, [sync](const QString& key) {
        if (key == QLatin1String(AppSettings::Key::StoreOfflineError) || key == QLatin1String(AppSettings::Key::Offline))
            sync();
    });
    sec.add(new InfoNote(QStringLiteral("XSEmu Core 从不报告它不具备的许可证。需要在线许可证验证的游戏会显示其自身的离线提示。")), 20);
    sec.finish();
    return sec.page;
}
