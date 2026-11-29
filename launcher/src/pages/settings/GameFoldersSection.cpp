#include "Sections.h"
#include "SettingsKit.h"

#include "app/Services.h"
#include "core/CoverArtService.h"
#include "core/DiskSpace.h"
#include "core/Format.h"
#include "core/Paths.h"
#include "widgets/Button.h"
#include "widgets/Icon.h"
#include "widgets/InfoNote.h"
#include "widgets/Text.h"
#include "widgets/Toggle.h"

#include <QDateTime>
#include <QDir>
#include <QFileDialog>
#include <QHBoxLayout>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLineEdit>
#include <QNetworkAccessManager>
#include <QNetworkReply>
#include <QNetworkRequest>
#include <QPainter>
#include <QPainterPath>
#include <QPointer>
#include <QVBoxLayout>

namespace {

// The bordered list of folders (Settings: Game folders).
class FolderList : public QWidget {
public:
    FolderList()
    {
        m_rows = new QVBoxLayout(this);
        m_rows->setContentsMargins(1, 1, 1, 1);
        m_rows->setSpacing(0);
        connect(&Theme::instance(), &Theme::changed, this, qOverload<>(&QWidget::update));
    }
    QVBoxLayout* rows() const { return m_rows; }

protected:
    void paintEvent(QPaintEvent*) override
    {
        QPainter p(this);
        p.setRenderHint(QPainter::Antialiasing);
        const QRectF r = QRectF(rect()).adjusted(0.5, 0.5, -0.5, -0.5);
        p.setPen(QPen(Theme::color(Theme::Role::Border), 1));
        p.setBrush(Theme::color(Theme::Role::Surface));
        p.drawRoundedRect(r, 11.5, 11.5);
        for (int i = 0; i + 1 < m_rows->count(); ++i) {
            if (QWidget* w = m_rows->itemAt(i)->widget())
                p.fillRect(QRect(1, w->geometry().bottom(), width() - 2, 1), Theme::color(Theme::Role::Border));
        }
    }

private:
    QVBoxLayout* m_rows;
};

bool inFolder(const QString& path, const QString& folder)
{
    const QString f = QDir::cleanPath(QDir(folder).absolutePath());
    const QString p = QDir::cleanPath(QDir(path).absolutePath());
    return p == f || p.startsWith(f + QLatin1Char('/'));
}

}

// Folders: AppSettings::gameFolders, scanned and watched by Library. Rescan: Library::rescan. The
// library always rescans at start and watches its folders, so those two rows say so. Cover art: the
// art downloads switch, clearing downloaded art, and the optional personal SteamGridDB key
// (CoverArtService); Test does a real search request with it.
QWidget* SettingsSections::gameFolders(Services& s, std::function<void()> addFolder)
{
    const SettingsKit::Section sec = SettingsKit::makeSection(
        QStringLiteral("游戏文件夹"), QStringLiteral("XSEmu Launcher 在这些文件夹中扫描已解压的游戏：每个子文件夹一个游戏，各带一个 MicrosoftGame.config。"));
    sec.caps(QStringLiteral("文件夹"));
    sec.body->addSpacing(8);
    auto* list = new FolderList;
    sec.add(list);
    auto* add = new Button(QStringLiteral("添加文件夹..."), Button::Variant::Secondary, Button::Size::Small);
    auto* addRow = new QWidget;
    auto* ah = new QHBoxLayout(addRow);
    ah->setContentsMargins(0, 10, 0, 0);
    ah->addWidget(add);
    ah->addStretch(1);
    sec.add(addRow);
    QObject::connect(add, &Button::clicked, addRow, [addFolder] { addFolder(); });

    auto scannedAt = std::make_shared<QDateTime>(QDateTime::currentDateTime());
    const auto refresh = [&s, list, scannedAt] {
        QVBoxLayout* rows = list->rows();
        while (QLayoutItem* item = rows->takeAt(0)) {
            delete item->widget();
            delete item;
        }
        const QStringList folders = s.settings.gameFolders();
        list->setVisible(!folders.isEmpty());
        for (const QString& folder : folders) {
            int count = 0;
            for (const Game& g : s.library.games())
                count += inFolder(g.folder, folder) ? 1 : 0;
            auto* row = new QWidget;
            auto* h = new QHBoxLayout(row);
            h->setContentsMargins(16, 12, 12, 12);
            h->setSpacing(12);
            h->addWidget(new IconView(QStringLiteral("folder"), Theme::Role::Text2, 16));
            auto* text = new QVBoxLayout;
            text->setSpacing(2);
            auto* name = new Label(QDir::toNativeSeparators(folder), Label::Style::Mono, Theme::Role::Text);
            name->setFont(Theme::mono(12));
            text->addWidget(name);
            const bool exists = QDir(folder).exists();
            const QString when = s.library.isScanning() ? QStringLiteral("扫描中...") : QStringLiteral("已扫描 %1").arg(Format::ago(*scannedAt));
            const QString facts = !exists ? QStringLiteral("未找到文件夹")
                                : count == 0 ? QStringLiteral("0 个游戏 · 未找到 MicrosoftGame.config")
                                             : QStringLiteral("%1 · %2").arg(count == 1 ? QStringLiteral("1 个游戏") : QStringLiteral("%1 个游戏").arg(count), when);
            text->addWidget(new Label(facts, Label::Style::Caption, count == 0 ? Theme::Role::Warning : Theme::Role::Text3));
            h->addLayout(text, 1);
            auto* rescan = new Button(QStringLiteral("重新扫描"), Button::Variant::Ghost, Button::Size::Tiny);
            auto* remove = new Button(QStringLiteral("移除"), Button::Variant::Ghost, Button::Size::Tiny);
            h->addWidget(rescan);
            h->addWidget(remove);
            QObject::connect(rescan, &Button::clicked, row, [&s] { s.library.rescan(); });
            QObject::connect(remove, &Button::clicked, row, [&s, folder] {
                QStringList f = s.settings.gameFolders();
                f.removeAll(folder);
                s.settings.setGameFolders(f);
            });
            rows->addWidget(row);
        }
        list->update();
    };
    refresh();
    QObject::connect(&s.library, &Library::gamesChanged, list, [refresh, scannedAt] {
        *scannedAt = QDateTime::currentDateTime();
        refresh();
    });
    QObject::connect(&s.library, &Library::scanStarted, list, refresh);
    QObject::connect(&s.settings, &AppSettings::changed, list, [refresh](const QString& key) {
        if (key == QLatin1String(AppSettings::Key::GameFolders))
            refresh();
    });

    sec.caps(QStringLiteral("扫描中"));
    auto* atStart = new Toggle;
    atStart->setChecked(true);
    sec.row(QStringLiteral("XSEmu Launcher 启动时重新扫描"), QStringLiteral("检测到你在它关闭时复制进来的游戏。"), atStart)
        ->setUnavailable(QStringLiteral("在此启动器中始终开启。"));
    auto* watch = new Toggle;
    watch->setChecked(true);
    sec.row(QStringLiteral("监视文件夹变化"), QStringLiteral("无需重启即可添加和移除游戏。"), watch)
        ->setUnavailable(QStringLiteral("在此启动器中始终开启。"));

    sec.caps(QStringLiteral("运行器"));
    auto* runnersRow = new QWidget;
    runnersRow->setObjectName(QStringLiteral("runnersFolder"));
    auto* rh = new QHBoxLayout(runnersRow);
    rh->setContentsMargins(0, 12, 0, 6);
    rh->setSpacing(8);
    auto* runnersPath = new SettingsKit::PathField;
    auto* runnersReset = new Button(QStringLiteral("使用默认"), Button::Variant::Ghost, Button::Size::Small);
    auto* runnersChange = new Button(QStringLiteral("更改..."), Button::Variant::Secondary, Button::Size::Small);
    runnersChange->setObjectName(QStringLiteral("runnersFolderChange"));
    rh->addWidget(runnersPath, 1);
    rh->addWidget(runnersReset);
    rh->addWidget(runnersChange);
    sec.add(runnersRow);
    auto* runnersHelp = new Label({}, Label::Style::Caption, Theme::Role::Text3);
    runnersHelp->setWordWrap(true);
    sec.add(runnersHelp);
    auto* runnersSpace = new InfoNote({}, Theme::Tone::Neutral, QStringLiteral("info"));
    runnersSpace->setObjectName(QStringLiteral("runnersFolderSpace"));
    sec.add(runnersSpace, 10);
    const auto refreshRunners = [&s, runnersPath, runnersReset, runnersChange, runnersHelp, runnersSpace] {
        const QString dir = Paths::runnersDir();
        runnersPath->setPath(QDir::toNativeSeparators(dir));
        const bool fromEnv = Paths::runnersDirFromEnvironment();
        runnersChange->setEnabled(!fromEnv);
        runnersReset->setVisible(!fromEnv && !s.settings.runnersFolder().isEmpty());
        runnersHelp->setText(fromEnv ? QStringLiteral("由环境中的 XSEMU_RUNNERS_DIR 设置。")
                                     : QStringLiteral("社区运行器在此下载和构建，并附带其构建所需的 Rust 工具链。已安装的运行器保持在原处；可使用运行器页面的“更改位置”移动。"));
        const DiskSpace::Check space = DiskSpace::checkRunnerFolder(dir);
        runnersSpace->setText(space.text);
        runnersSpace->setTone(space.low ? Theme::Tone::Warning : Theme::Tone::Neutral);
    };
    refreshRunners();
    const auto chooseRunners = [&s, runnersSpace](const QString& dir) {
        QString error;
        if (!s.runners.setRunnersFolder(dir, &error)) {
            runnersSpace->setText(error);
            runnersSpace->setTone(Theme::Tone::Danger);
        }
    };
    QObject::connect(runnersChange, &Button::clicked, runnersRow, [runnersRow, chooseRunners] {
        const QString dir = QFileDialog::getExistingDirectory(runnersRow->window(), QStringLiteral("选择运行器文件夹"), Paths::runnersDir());
        if (!dir.isEmpty())
            chooseRunners(dir);
    });
    QObject::connect(runnersReset, &Button::clicked, runnersRow, [chooseRunners] { chooseRunners({}); });
    QObject::connect(&s.settings, &AppSettings::changed, runnersRow, [refreshRunners](const QString& key) {
        if (key == QLatin1String(AppSettings::Key::RunnersFolder))
            refreshRunners();
    });
    SettingsKit::onShow(sec.page, refreshRunners);

    sec.caps(QStringLiteral("封面图片"));
    auto* lookups = new Toggle;
    lookups->setChecked(s.settings.artLookups());
    QObject::connect(lookups, &Toggle::toggled, &s.settings, &AppSettings::setArtLookups);
    sec.row(QStringLiteral("下载游戏封面"),
            QStringLiteral("On by default. XSEmu looks each game up on SteamGridDB by its name and downloads its cover, banner, logo and icon, "
                           "then keeps them on this PC. No key needed. Off: nothing is downloaded and games show the No cover art tile."),
            lookups);
    auto* clearArt = new Button(QStringLiteral("清除"), Button::Variant::Secondary, Button::Size::Small);
    QObject::connect(clearArt, &Button::clicked, clearArt, [&s] { s.covers.clearCache(); });
    sec.row(QStringLiteral("已下载封面"), QStringLiteral("删除已下载的封面并重新查询所有游戏。你自己选择的图片会保留。"), clearArt);

    auto* key = new QLineEdit(s.settings.steamGridDbKey());
    key->setProperty("framed", true);
    key->setEchoMode(QLineEdit::Password);
    key->setPlaceholderText(QStringLiteral("可选"));
    key->setFixedWidth(200);
    auto* test = new Button(QStringLiteral("测试"), Button::Variant::Secondary, Button::Size::Small);
    auto* clearKey = new Button(QStringLiteral("清除"), Button::Variant::Ghost, Button::Size::Small);
    SettingsKit::Row* keyRow = sec.row(QStringLiteral("个人 SteamGridDB 密钥"),
                                       QStringLiteral("Advanced. With a key of your own (steamgriddb.com, Preferences, API) XSEmu asks SteamGridDB directly "
                                                      "instead of going through XSEmu's art service. Leave it empty to use the service."));
    keyRow->addControl(key);
    keyRow->addControl(test);
    keyRow->addControl(clearKey);
    auto* result = new Label({}, Label::Style::Caption, Theme::Role::Text3);
    result->setWordWrap(true);
    result->hide();
    sec.add(result);
    QObject::connect(key, &QLineEdit::editingFinished, key, [&s, key] { s.settings.setSteamGridDbKey(key->text()); });
    QObject::connect(clearKey, &Button::clicked, key, [&s, key, result] {
        key->clear();
        s.settings.setSteamGridDbKey({});
        result->hide();
    });
    auto* net = new QNetworkAccessManager(key);
    QObject::connect(test, &Button::clicked, key, [&s, key, test, result, net] {
        const QString k = key->text().trimmed();
        if (k.isEmpty()) {
            result->setText(QStringLiteral("请先输入密钥。"));
            result->setRole(Theme::Role::Warning);
            result->show();
            return;
        }
        s.settings.setSteamGridDbKey(k);
        QNetworkRequest req(CoverArtService::searchUrl(QUrl(QString::fromLatin1(CoverArtService::kApiBase)), QStringLiteral("test")));
        req.setRawHeader("Authorization", "Bearer " + k.toUtf8());
        req.setTransferTimeout(10000);
        test->setEnabled(false);
        result->setText(QStringLiteral("正在询问 SteamGridDB..."));
        result->setRole(Theme::Role::Text3);
        result->show();
        QNetworkReply* reply = net->get(req);
        QObject::connect(reply, &QNetworkReply::finished, test, [reply, test, result] {
            reply->deleteLater();
            test->setEnabled(true);
            const int code = reply->attribute(QNetworkRequest::HttpStatusCodeAttribute).toInt();
            const QJsonObject body = QJsonDocument::fromJson(reply->readAll()).object();
            if (code == 200 && body.value(QStringLiteral("success")).toBool()) {
                result->setText(QStringLiteral("密钥有效：SteamGridDB 已响应搜索。"));
                result->setRole(Theme::Role::Success);
            } else if (code == 401 || code == 403) {
                result->setText(QStringLiteral("SteamGridDB 拒绝此密钥。"));
                result->setRole(Theme::Role::Danger);
            } else {
                result->setText(QStringLiteral("无法连接 SteamGridDB：%1").arg(reply->errorString()));
                result->setRole(Theme::Role::Danger);
            }
        });
    });
    sec.finish();
    return sec.page;
}
