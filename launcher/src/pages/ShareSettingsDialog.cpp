#include "ShareSettingsDialog.h"

#include "ImportSettingsDialog.h"
#include "ProfileCard.h"
#include "settings/SettingsKit.h"

#include "app/Services.h"
#include "core/SettingsProfile.h"
#include "widgets/Button.h"
#include "widgets/Card.h"
#include "widgets/Dialog.h"
#include "widgets/InfoNote.h"
#include "widgets/Text.h"

#include <QClipboard>
#include <QDir>
#include <QFile>
#include <QFileDialog>
#include <QGridLayout>
#include <QGuiApplication>
#include <QHBoxLayout>
#include <QLineEdit>
#include <QRegularExpression>
#include <QSaveFile>
#include <QTimer>
#include <QVBoxLayout>

namespace {

constexpr int kDiscordLimit = 2000;

QString madeOn(const SettingsProfile::Profile& p)
{
    QStringList parts;
    if (!p.gpuModel.isEmpty())
        parts << QStringLiteral("制作于 %1").arg(p.gpuModel);
    if (!p.launcherVersion.isEmpty())
        parts << QStringLiteral("启动器 %1").arg(p.launcherVersion);
    return parts.join(QStringLiteral(" \u00B7 "));
}

QString breakableCode(const QString& code)
{
    constexpr qsizetype group = 4;
    const QStringView text(code);
    QString out;
    for (qsizetype i = 0; i < text.size(); i += group) {
        if (i > 0)
            out += QChar(0x200B);
        out += text.sliced(i, qMin(group, text.size() - i));
    }
    return out;
}

void open(QWidget* window, Services& s, SettingsProfile::Profile profile, const QString& title)
{
    const HardwareInfo& hw = s.hardware.info();
    profile.launcherVersion = QStringLiteral(XSEMU_VERSION);
    if (s.hardware.ready()) {
        profile.gpuVendor = Runners::vendorName(hw.gpuVendorId);
        profile.gpuModel = hw.gpuName;
    }

    auto* d = new Dialog(window, 560);
    d->setObjectName(QStringLiteral("shareSettings"));
    d->setIcon(QStringLiteral("external"), int(Theme::Tone::Accent));
    d->setTitle(title);
    QVBoxLayout* b = d->body();
    b->setSpacing(0);
    auto* lead = new Label(QStringLiteral("任何拥有 XSEmu Launcher 的人都可以粘贴此代码或打开文件。在应用任何更改之前，他们会看到确切的变更内容。"),
                           Label::Style::Small, Theme::Role::Text2);
    lead->setWordWrap(true);
    b->addWidget(lead);
    b->addSpacing(16);

    auto* fields = new QGridLayout;
    fields->setHorizontalSpacing(12);
    fields->setVerticalSpacing(8);
    auto* name = new QLineEdit(profile.name);
    name->setProperty("framed", true);
    name->setMaxLength(SettingsProfile::kNameMax);
    auto* note = new QLineEdit(profile.note);
    note->setObjectName(QStringLiteral("shareNote"));
    note->setProperty("framed", true);
    note->setMaxLength(SettingsProfile::kNoteMax);
    note->setPlaceholderText(QStringLiteral("这些设置的用途（可选）"));
    fields->addWidget(new Label(QStringLiteral("名称"), Label::Style::Small, Theme::Role::Text2), 0, 0);
    fields->addWidget(name, 0, 1);
    fields->addWidget(new Label(QStringLiteral("注意"), Label::Style::Small, Theme::Role::Text2), 1, 0);
    fields->addWidget(note, 1, 1);
    fields->setColumnMinimumWidth(0, 48);
    b->addLayout(fields);
    b->addSpacing(16);

    auto* card = new ProfileCard(QStringLiteral("已包含"));
    for (const SettingsProfile::KeySpec& spec : SettingsProfile::keys()) {
        const QVariant v = profile.values.value(spec.key);
        if (!v.isValid())
            continue;
        const bool pinned = spec.kind == SettingsProfile::KeySpec::Kind::Runner && !profile.runnerVersion.isEmpty();
        QString value = SettingsProfile::valueLabel(spec.key, v);
        if (pinned)
            value = QStringLiteral("%1 · 已锁定 %2").arg(value, profile.runnerVersion);
        else if (spec.kind == SettingsProfile::KeySpec::Kind::RunProfile)
            value += QStringLiteral(" · 此电脑上的路径保留在此处");
        card->addRow(spec.label, value);
    }
    const bool empty = profile.values.isEmpty();
    if (empty)
        card->addMessage(QStringLiteral("尚无分享内容：此游戏使用启动器默认设置。请先在其详情中选择覆盖项。"));
    card->setTrailing(empty ? QStringLiteral("无") : profile.values.size() == 1 ? QStringLiteral("1 项设置") : QStringLiteral("%1 项设置").arg(profile.values.size()));
    b->addWidget(card);
    if (const QString made = madeOn(profile); !made.isEmpty()) {
        b->addSpacing(8);
        auto* origin = new Label(made, Label::Style::Caption, Theme::Role::Text3);
        origin->setWordWrap(true);
        b->addWidget(origin);
    }
    b->addSpacing(16);

    b->addWidget(new Label(QStringLiteral("分享码"), Label::Style::Caps, Theme::Role::Text3));
    b->addSpacing(8);
    auto* box = new Card(Card::Kind::Sunken, Metrics::RadiusLg);
    auto* bv = new QVBoxLayout(box);
    bv->setContentsMargins(12, 10, 12, 10);
    auto* codeText = new Label({}, Label::Style::Mono, Theme::Role::Text);
    codeText->setObjectName(QStringLiteral("shareCode"));
    codeText->setWordWrap(true);
    bv->addWidget(codeText);
    b->addWidget(box);
    b->addSpacing(6);
    auto* length = new Label({}, Label::Style::Caption, Theme::Role::Text3);
    length->setWordWrap(true);
    b->addWidget(length);
    b->addSpacing(14);
    b->addWidget(new InfoNote(QStringLiteral("仅分享上述设置。路径、密钥、游戏库、游玩时间和预热记录都保留在此电脑上。")));

    auto* save = new Button(QStringLiteral("保存文件..."), Button::Variant::Secondary, Button::Size::Small, QStringLiteral("download"));
    auto* done = new Button(QStringLiteral("完成"), Button::Variant::Secondary, Button::Size::Small);
    auto* copy = new Button(QStringLiteral("复制代码"), Button::Variant::Primary, Button::Size::Small);
    copy->setObjectName(QStringLiteral("copyShareCode"));
    save->setEnabled(!empty);
    copy->setEnabled(!empty);
    d->addButton(save, true);
    d->addButton(done);
    d->addButton(copy);
    QObject::connect(done, &Button::clicked, d, &Dialog::dismiss);

    auto current = std::make_shared<SettingsProfile::Profile>(profile);
    const auto refresh = [current, name, note, codeText, length] {
        current->name = name->text();
        current->note = note->text();
        const QString code = SettingsProfile::toCode(*current);
        codeText->setText(breakableCode(code));
        codeText->setProperty("code", code);
        length->setText(code.size() <= kDiscordLimit ? QStringLiteral("%1 characters \u00B7 fits in one chat message").arg(code.size())
                                                      : QStringLiteral("%1 characters \u00B7 too long for one chat message: save a file instead").arg(code.size()));
    };
    refresh();
    QObject::connect(name, &QLineEdit::textChanged, d, refresh);
    QObject::connect(note, &QLineEdit::textChanged, d, refresh);
    QObject::connect(copy, &Button::clicked, d, [copy, codeText] {
        QGuiApplication::clipboard()->setText(codeText->property("code").toString());
        copy->setText(QStringLiteral("已复制"));
        copy->setIconName(QStringLiteral("check"));
        QTimer::singleShot(1600, copy, [copy] {
            copy->setText(QStringLiteral("复制代码"));
            copy->setIconName({});
        });
    });
    QObject::connect(save, &Button::clicked, d, [d, current] {
        QString base = current->name.trimmed();
        base.replace(QRegularExpression(QStringLiteral("[\\\\/:*?\"<>|]+")), QStringLiteral(" "));
        if (base.isEmpty())
            base = QStringLiteral("XSEmu 设置");
        const QString path = QFileDialog::getSaveFileName(d->window(), QStringLiteral("保存设置"),
                                                          QDir::home().filePath(base + QLatin1Char('.') + QLatin1String(SettingsProfile::kFileSuffix)),
                                                          QStringLiteral("XSEmu 设置 (*.%1)").arg(QLatin1String(SettingsProfile::kFileSuffix)));
        if (path.isEmpty())
            return;
        QSaveFile f(path);
        if (f.open(QIODevice::WriteOnly) && f.write(SettingsProfile::toJson(*current)) >= 0 && f.commit())
            d->dismiss();
    });
    d->open();
}

}

void SettingsShare::openForGame(QWidget* window, Services& s, const QString& titleId)
{
    QString title = titleId;
    for (const Game& g : s.library.games()) {
        if (g.titleId() == titleId)
            title = g.title();
    }
    open(window, s, SettingsProfile::fromGame(s.settings, titleId, title), QStringLiteral("分享 %1 设置").arg(title));
}

void SettingsShare::openForDefaults(QWidget* window, Services& s)
{
    open(window, s, SettingsProfile::fromDefaults(s.settings), QStringLiteral("分享你的 XSEmu 默认设置"));
}

void SettingsShare::addSettingsRows(const SettingsKit::Section& sec, Services& s)
{
    sec.caps(QStringLiteral("分享设置"));
    auto* share = new Button(QStringLiteral("分享..."), Button::Variant::Secondary, Button::Size::Small);
    share->setObjectName(QStringLiteral("shareDefaults"));
    QObject::connect(share, &Button::clicked, share, [share, &s] { openForDefaults(share->window(), s); });
    sec.row(QStringLiteral("分享设置"),
            QStringLiteral("你的模拟器默认设置，以可粘贴到聊天中的代码或 .xsemu-settings 文件形式提供。绝不包含路径和密钥。"), share);
    auto* paste = new Button(QStringLiteral("粘贴代码"), Button::Variant::Secondary, Button::Size::Small);
    paste->setToolTip(QStringLiteral("Ctrl+Shift+V"));
    auto* file = new Button(QStringLiteral("打开文件..."), Button::Variant::Secondary, Button::Size::Small);
    QObject::connect(paste, &Button::clicked, paste, [paste, &s] { SettingsImport::fromClipboard(paste->window(), s); });
    QObject::connect(file, &Button::clicked, file, [file, &s] { SettingsImport::chooseFile(file->window(), s); });
    SettingsKit::Row* row = sec.row(QStringLiteral("导入设置"),
                                    QStringLiteral("粘贴分享码（Ctrl+Shift+V）、打开文件或将文件拖到窗口上。你会先看到将要发生的更改。"), paste);
    row->addControl(file);
}
