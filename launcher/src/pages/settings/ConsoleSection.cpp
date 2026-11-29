#include "Sections.h"
#include "SettingsKit.h"

#include "app/Services.h"
#include "widgets/ChoiceCard.h"
#include "widgets/InfoNote.h"

#include <QButtonGroup>
#include <QHBoxLayout>

// device_type: written into each title's xcl.toml at launch (LaunchConfig), unless the game has its
// own override.
QWidget* SettingsSections::console(Services& s)
{
    const SettingsKit::Section sec = SettingsKit::makeSection(
        QStringLiteral("主机模式"),
        QStringLiteral("XSEmu Core 向游戏报告的 Xbox Series 型号。它决定游戏使用的内存预算和分辨率目标。"));
    sec.caps(QStringLiteral("设备类型"));
    sec.body->addSpacing(12);
    auto* cards = new QWidget;
    auto* h = new QHBoxLayout(cards);
    h->setContentsMargins(0, 0, 0, 0);
    h->setSpacing(10);
    auto* seriesS = new ChoiceCard(QStringLiteral("Series S"), QStringLiteral("lockhart · 8 GB title memory"),
                                   QStringLiteral("较低的分辨率目标和更小的分配。XSEmu Core 针对此型号进行了调优。"),
                                   QStringLiteral("DEFAULT"));
    auto* seriesX = new ChoiceCard(QStringLiteral("Series X"), QStringLiteral("anaconda · 13.5 GB title memory"),
                                   QStringLiteral("更高的分辨率目标和更大的分配。需要更多内存和显存。"));
    auto* group = new QButtonGroup(cards);
    group->addButton(seriesS, 0);
    group->addButton(seriesX, 1);
    h->addWidget(seriesS, 1);
    h->addWidget(seriesX, 1);
    sec.add(cards);
    const auto sync = [&s, seriesS, seriesX] {
        const bool x = s.settings.defaultDeviceType() == QLatin1String("anaconda");
        seriesS->setChecked(!x);
        seriesX->setChecked(x);
    };
    sync();
    QObject::connect(group, &QButtonGroup::idClicked, cards, [&s](int id) {
        s.settings.setDefaultDeviceType(id == 1 ? QStringLiteral("anaconda") : QStringLiteral("lockhart"));
    });
    QObject::connect(&s.settings, &AppSettings::changed, cards, [sync](const QString& key) {
        if (key == QLatin1String(AppSettings::Key::DefaultDeviceType))
            sync();
    });
    sec.add(new InfoNote(QStringLiteral("切换在下次启动时生效。着色器缓存由两种型号共享，游戏详情中的自身设置优先于此默认设置。")), 20);
    sec.finish();
    return sec.page;
}
