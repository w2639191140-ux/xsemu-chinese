#include "CustomRunnerDialog.h"

#include "app/Services.h"
#include "core/CustomRunner.h"
#include "widgets/Button.h"
#include "widgets/Dialog.h"
#include "widgets/Text.h"

#include <QJsonDocument>
#include <QLineEdit>
#include <QNetworkAccessManager>
#include <QNetworkReply>
#include <QVBoxLayout>

#include <functional>
#include <memory>

namespace {

constexpr qsizetype kGithubResponseLimit = 2 * 1024 * 1024;

class CustomRunnerDialog : public Dialog {
public:
    CustomRunnerDialog(QWidget* window, Services& services)
        : Dialog(window, 560)
        , m_services(services)
        , m_network(new QNetworkAccessManager(this))
        , m_url(new QLineEdit)
        , m_status(new Label({}, Label::Style::Small, Theme::Role::Text2))
        , m_action(new Button(QStringLiteral("检查仓库"), Button::Variant::Primary, Button::Size::Small))
    {
        setObjectName(QStringLiteral("customRunnerDialog"));
        setTitle(QStringLiteral("添加自定义运行器"));
        auto* hint = new Label(QStringLiteral("粘贴具有 VIctory Rust 工作区布局的公开 GitHub 仓库 URL。"),
                               Label::Style::Small, Theme::Role::Text2);
        hint->setWordWrap(true);
        body()->addWidget(hint);
        body()->addSpacing(12);
        m_url->setObjectName(QStringLiteral("customRunnerUrl"));
        m_url->setAccessibleName(QStringLiteral("GitHub 仓库 URL"));
        m_url->setPlaceholderText(QStringLiteral("https://github.com/owner/repository"));
        m_url->setProperty("framed", true);
        m_url->setMaxLength(220);
        body()->addWidget(m_url);
        body()->addSpacing(12);
        m_status->setObjectName(QStringLiteral("customRunnerStatus"));
        m_status->setTextFormat(Qt::PlainText);
        m_status->setTextInteractionFlags(Qt::TextSelectableByMouse);
        m_status->setWordWrap(true);
        body()->addWidget(m_status);
        m_action->setObjectName(QStringLiteral("customRunnerAction"));
        m_action->setEnabled(false);
        auto* cancel = new Button(QStringLiteral("取消"), Button::Variant::Secondary, Button::Size::Small);
        connect(cancel, &Button::clicked, this, &Dialog::dismiss);
        addButton(cancel);
        addButton(m_action);
        connect(m_url, &QLineEdit::textChanged, this, [this] {
            m_source = {};
            m_action->setText(QStringLiteral("检查仓库"));
            m_action->setEnabled(!m_url->text().trimmed().isEmpty());
            m_status->clear();
        });
        connect(m_url, &QLineEdit::returnPressed, this, [this] {
            if (!m_url->isReadOnly() && m_source.isEmpty())
                inspect();
        });
        connect(m_action, &Button::clicked, this, [this] {
            if (m_source.isEmpty()) {
                inspect();
                return;
            }
            QString error;
            if (m_services.runners.buildCustom(m_repo, m_source, &error))
                dismiss();
            else
                m_status->setText(error);
        });
    }

private:
    void failed(const QString& message)
    {
        m_url->setReadOnly(false);
        m_action->setEnabled(true);
        m_status->setText(message);
    }

    void request(const QString& suffix, std::function<void(const QJsonObject&)> done)
    {
        QNetworkRequest request(QUrl(QStringLiteral("https://api.github.com/repos/") + m_repo + suffix));
        request.setAttribute(QNetworkRequest::RedirectPolicyAttribute, QNetworkRequest::SameOriginRedirectPolicy);
        request.setRawHeader("Accept", "application/vnd.github+json");
        request.setRawHeader("User-Agent", "XSEmuLauncher");
        request.setTransferTimeout(15000);
        QNetworkReply* reply = m_network->get(request);
        auto bytes = std::make_shared<QByteArray>();
        const auto receive = [bytes, reply] {
            if (bytes->size() <= kGithubResponseLimit)
                bytes->append(reply->read(kGithubResponseLimit + 1 - bytes->size()));
            if (bytes->size() > kGithubResponseLimit && reply->isRunning())
                reply->abort();
        };
        connect(reply, &QNetworkReply::readyRead, this, receive);
        connect(reply, &QNetworkReply::finished, this, [this, reply, bytes, done = std::move(done), receive] {
            receive();
            reply->deleteLater();
            if (reply->error() != QNetworkReply::NoError || bytes->size() > kGithubResponseLimit) {
                const int code = reply->attribute(QNetworkRequest::HttpStatusCodeAttribute).toInt();
                failed(code == 404 ? QStringLiteral("GitHub 在此 URL 找不到公开仓库。")
                                   : QStringLiteral("无法检查 GitHub 上的仓库。请检查网络连接或稍后重试。"));
                return;
            }
            const QJsonObject value = QJsonDocument::fromJson(*bytes).object();
            if (value.isEmpty())
                failed(QStringLiteral("GitHub 未返回可用的源码记录。"));
            else
                done(value);
        });
    }

    void inspect()
    {
        m_repo = CustomRunner::githubRepo(m_url->text()).toLower();
        if (m_repo.isEmpty()) {
            failed(QStringLiteral("Use a repository URL such as https://github.com/owner/repository."));
            return;
        }
        m_url->setReadOnly(true);
        m_action->setEnabled(false);
        m_status->setText(QStringLiteral("正在检查 GitHub 上的默认分支…"));
        request(QStringLiteral("/commits/HEAD"), [this](const QJsonObject& value) {
            QJsonObject source{{QStringLiteral("commit"), value.value(QStringLiteral("sha"))},
                               {QStringLiteral("tree"), value.value(QStringLiteral("commit")).toObject().value(QStringLiteral("tree")).toObject().value(QStringLiteral("sha"))},
                               {QStringLiteral("needsTables"), false}};
            const auto pin = CustomRunner::victory(m_repo, source);
            if (!pin) {
                failed(QStringLiteral("GitHub 未返回可锁定的提交和树。"));
                return;
            }
            request(QStringLiteral("/git/trees/%1?recursive=1").arg(pin->tree), [this, source, pin = *pin](const QJsonObject& tree) mutable {
                bool needsTables = false;
                if (tree.value(QStringLiteral("sha")).toString() != pin.tree || !CustomRunner::matchesVictory(tree, &needsTables)) {
                    failed(QStringLiteral("此提交与支持的 VIctory 工作区不匹配。它需要有 Cargo 锁文件以及 VIctory app 和 format crate。"));
                    return;
                }
                source.insert(QStringLiteral("needsTables"), needsTables);
                m_source = source;
                m_url->setReadOnly(false);
                m_action->setText(QStringLiteral("构建并安装"));
                m_action->setEnabled(pin.isPinned());
                m_status->setText(QStringLiteral("在提交 %1 处找到 VIctory 布局。\n\n%2").arg(
                    pin.commit, pin.isPinned()
                        ? QStringLiteral("Build and install compiles victory.exe on this PC. The project and its dependencies can run code during the build. Continue only if you trust this source. The executable won’t launch automatically.")
                        : QStringLiteral("构建此运行器需要 64 位 Windows。")));
            });
        });
    }

    Services& m_services;
    QNetworkAccessManager* m_network;
    QLineEdit* m_url;
    Label* m_status;
    Button* m_action;
    QString m_repo;
    QJsonObject m_source;
};

}

void openCustomRunnerDialog(QWidget* window, Services& services)
{
    (new CustomRunnerDialog(window, services))->open();
}
