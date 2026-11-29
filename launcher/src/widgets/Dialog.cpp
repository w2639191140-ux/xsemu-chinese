#include "Dialog.h"

#include "Button.h"
#include "Card.h"
#include "Icon.h"
#include "Text.h"
#include "theme/Theme.h"

#include <QEvent>
#include <QHBoxLayout>
#include <QKeyEvent>
#include <QPainter>
#include <QScrollArea>
#include <QVBoxLayout>

namespace {

class IconTile : public QWidget {
public:
    IconTile(const QString& icon, Theme::Tone tone)
        : m_icon(icon)
        , m_tone(tone)
    {
        setFixedSize(36, 36);
    }

protected:
    void paintEvent(QPaintEvent*) override
    {
        QPainter p(this);
        p.setRenderHint(QPainter::Antialiasing);
        p.setPen(Qt::NoPen);
        p.setBrush(Theme::toneSoft(m_tone));
        p.drawRoundedRect(QRectF(rect()), 8, 8);
        Icon::paint(p, QRectF(rect()), m_icon, Theme::toneColor(m_tone), 16);
    }

private:
    QString m_icon;
    Theme::Tone m_tone;
};

}

Dialog::Dialog(QWidget* window, int width)
    : QWidget(window)
    , m_width(width)
    , m_card(new Card(Card::Kind::Surface, 16, this))
    , m_header(new QVBoxLayout(new QWidget))
    , m_scroll(new QScrollArea)
    , m_body(new QVBoxLayout(new QWidget))
    , m_buttons(new QHBoxLayout(new QWidget))
{
    setAttribute(Qt::WA_DeleteOnClose);
    setFocusPolicy(Qt::StrongFocus);
    m_card->setObjectName(QStringLiteral("dialogCard"));
    m_scroll->setObjectName(QStringLiteral("dialogBody"));
    auto* v = new QVBoxLayout(m_card);
    v->setContentsMargins(24, 24, 24, 22);
    v->setSpacing(0);
    m_header->setContentsMargins(0, 0, 0, 12);
    m_header->setSpacing(10);
    m_header->parentWidget()->hide();
    v->addWidget(m_header->parentWidget());
    m_body->setContentsMargins(0, 0, 0, 0);
    m_body->setSpacing(12);
    m_scroll->setFrameShape(QFrame::NoFrame);
    m_scroll->setWidgetResizable(true);
    m_scroll->setWidget(m_body->parentWidget());
    m_scroll->viewport()->setAutoFillBackground(false);
    m_scroll->widget()->setAutoFillBackground(false);
    v->addWidget(m_scroll, 1);
    m_buttons->setContentsMargins(0, 22, 0, 0);
    m_buttons->setSpacing(8);
    m_buttons->addStretch(1);
    m_buttons->parentWidget()->hide();
    v->addWidget(m_buttons->parentWidget());
    window->installEventFilter(this);
    m_card->installEventFilter(this);
    m_scroll->widget()->installEventFilter(this);
    connect(&Theme::instance(), &Theme::changed, this, qOverload<>(&QWidget::update));
}

void Dialog::setIcon(const QString& icon, int tone)
{
    delete m_iconTile;
    m_iconTile = new IconTile(icon, Theme::Tone(tone));
    m_iconTile->setObjectName(QStringLiteral("dialogIcon"));
    m_header->insertWidget(0, m_iconTile, 0, Qt::AlignLeft);
    m_header->parentWidget()->show();
}

void Dialog::setTitle(const QString& title)
{
    if (!m_titleLabel) {
        m_titleLabel = new Label(title, Label::Style::SectionTitle);
        static_cast<Label*>(m_titleLabel)->setWordWrap(true);
        m_header->addWidget(m_titleLabel);
        m_header->parentWidget()->show();
        return;
    }
    static_cast<Label*>(m_titleLabel)->setText(title);
}

void Dialog::setHeaderSpacing(int iconToTitle, int titleToBody)
{
    m_header->setSpacing(iconToTitle);
    m_header->setContentsMargins(0, 0, 0, titleToBody);
}

void Dialog::addButton(Button* button, bool left)
{
    if (left)
        m_buttons->insertWidget(m_leftButtons++, button);
    else
        m_buttons->addWidget(button);
    m_buttons->parentWidget()->show();
}

void Dialog::open()
{
    place();
    raise();
    show();
    setFocus();
}

void Dialog::place()
{
    setGeometry(parentWidget()->rect());
    constexpr int margin = 12;
    const QSize room(qMax(0, width() - 2 * margin), qMax(0, height() - 2 * margin));
    const int cardWidth = qMin(m_width, room.width());
    const auto insets = m_card->layout()->contentsMargins();
    const int contentWidth = qMax(0, cardWidth - insets.left() - insets.right());
    const auto preferredHeight = [contentWidth](QLayout* layout) {
        return layout->hasHeightForWidth() ? layout->totalHeightForWidth(contentWidth) : layout->totalSizeHint().height();
    };
    const int wanted = insets.top() + insets.bottom() + preferredHeight(m_body)
                       + (m_header->parentWidget()->isHidden() ? 0 : preferredHeight(m_header))
                       + (m_buttons->parentWidget()->isHidden() ? 0 : preferredHeight(m_buttons));
    const int cardHeight = qMin(wanted, room.height());
    m_card->setGeometry((width() - cardWidth) / 2, (height() - cardHeight) / 2, cardWidth, cardHeight);
}

void Dialog::dismiss()
{
    emit closed();
    close();
}

bool Dialog::eventFilter(QObject* o, QEvent* e)
{
    if ((o == parentWidget() && e->type() == QEvent::Resize)
        || ((o == m_card || o == m_scroll->widget()) && e->type() == QEvent::LayoutRequest && isVisible()))
        place();
    return QWidget::eventFilter(o, e);
}

void Dialog::keyPressEvent(QKeyEvent* e)
{
    if (e->key() == Qt::Key_Escape) {
        dismiss();
        return;
    }
    QWidget::keyPressEvent(e);
}

void Dialog::mousePressEvent(QMouseEvent*)
{
}

void Dialog::paintEvent(QPaintEvent*)
{
    QPainter p(this);
    p.fillRect(rect(), Theme::color(Theme::Role::Scrim));
}
