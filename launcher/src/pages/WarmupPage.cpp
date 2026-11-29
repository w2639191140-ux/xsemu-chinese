#include "WarmupPage.h"

#include "PageScaffold.h"
#include "RunsWithPicker.h"
#include "app/Services.h"
#include "core/Format.h"
#include "core/LaunchConfig.h"
#include "core/Runner.h"
#include "core/ShaderCacheInfo.h"
#include "settings/SettingsKit.h"
#include "shell/MainWindow.h"
#include "widgets/Badge.h"
#include "widgets/Button.h"
#include "widgets/CoverThumb.h"
#include "widgets/Icon.h"
#include "widgets/PageHeader.h"
#include "widgets/ProgressBlock.h"
#include "widgets/Text.h"

#include <QDesktopServices>
#include <QFileInfo>
#include <QGridLayout>
#include <QHBoxLayout>
#include <QPainter>
#include <QPainterPath>
#include <QUrl>
#include <QVBoxLayout>

namespace {

class Rule : public QWidget {
public:
    Rule() { setFixedHeight(1); }

protected:
    void paintEvent(QPaintEvent*) override
    {
        QPainter p(this);
        p.fillRect(rect(), Theme::color(Theme::Role::Border));
    }
};

// The amber banner while a game holds the one XSEmu slot (Warm-up: blocked).
class Banner : public QWidget {
public:
    Banner() { connect(&Theme::instance(), &Theme::changed, this, qOverload<>(&QWidget::update)); }

protected:
    void paintEvent(QPaintEvent*) override
    {
        QPainter p(this);
        p.setRenderHint(QPainter::Antialiasing);
        QPainterPath path;
        path.addRoundedRect(QRectF(rect()), 12, 12);
        p.fillPath(path, Theme::toneSoft(Theme::Tone::Warning));
        const QRectF disc(20, (height() - 22) / 2.0, 22, 22);
        p.setPen(Qt::NoPen);
        p.setBrush(Theme::withAlpha(Theme::color(Theme::Role::Warning), 0.14));
        p.drawEllipse(disc);
        Icon::paint(p, disc, QStringLiteral("lock"), Theme::color(Theme::Role::Warning), 12);
    }
};

QString phaseText(const WarmupController::Progress& pr)
{
    const int i = WarmupController::phaseIndex(pr.phase);
    if (i < 0)
        return WarmupController::phaseLabel(pr.phase);
    return QStringLiteral("%1 · 第 %2 阶段，共 %3").arg(WarmupController::phaseLabel(pr.phase)).arg(i + 1).arg(WarmupController::phases().size());
}

QString ramText(qint64 mb)
{
    return mb < 1024 ? QStringLiteral("%1 MB").arg(mb) : Format::gigabytesFromMb(mb);
}

// The emulator's message as a sentence: capital first letter, full stop.
QString sentence(QString s)
{
    s = s.trimmed();
    if (s.isEmpty())
        return s;
    s[0] = s[0].toUpper();
    if (!s.endsWith(QLatin1Char('.')))
        s += QLatin1Char('.');
    return s;
}

// "27,292 / 41,906", or just the count when the pass reported no comparable total.
QString builtOf(qint64 done, qint64 total)
{
    return total > 0 && done <= total ? QStringLiteral("%1 / %2").arg(Format::count(done), Format::count(total)) : Format::count(done);
}

double fractionOf(qint64 done, qint64 total)
{
    return total > 0 ? qMin(1.0, double(done) / double(total)) : 0.0;
}

struct RunResult {
    QString text;
    Theme::Tone tone;
};

Theme::Role toneText(Theme::Tone tone)
{
    switch (tone) {
    case Theme::Tone::Neutral: return Theme::Role::Text2;
    case Theme::Tone::Accent: return Theme::Role::AccentText;
    case Theme::Tone::Success: return Theme::Role::Success;
    case Theme::Tone::Warning: return Theme::Role::Warning;
    case Theme::Tone::Danger: return Theme::Role::Danger;
    }
    return Theme::Role::Text2;
}

RunResult runResult(const WarmupRun& run)
{
    if (const RunnerSpec* spec = run.runnerId.isEmpty() ? nullptr : Runners::find(run.runnerId)) {
        WarmupRun plain = run;
        plain.runnerId.clear();
        RunResult r = runResult(plain);
        r.text += QStringLiteral(" \u00B7 ") + spec->name;
        return r;
    }
    switch (run.result) {
    case WarmupRun::Result::Finished: return {QStringLiteral("已完成"), Theme::Tone::Success};
    case WarmupRun::Result::Cancelled: return {QStringLiteral("已取消"), Theme::Tone::Neutral};
    case WarmupRun::Result::StoppedPartWay:
        return {run.stoppedForRam ? QStringLiteral("已停止 · 可用内存低于 1 GB") : QStringLiteral("中途停止"), Theme::Tone::Warning};
    case WarmupRun::Result::Failed: return {QStringLiteral("失败 · 退出代码 %1").arg(Format::exitCode(run.exitCode)), Theme::Tone::Danger};
    case WarmupRun::Result::NothingToBuild: return {QStringLiteral("尚无构建内容"), Theme::Tone::Warning};
    }
    return {};
}

QString stateSentence(const QString& name, TitleShaderState st)
{
    switch (st) {
    case TitleShaderState::Ready: return QStringLiteral("%1 就绪").arg(name);
    case TitleShaderState::NeverWarmed: return QStringLiteral("%1 从未预热过").arg(name);
    case TitleShaderState::LastRunIncomplete: return QStringLiteral("%1 上次预热中途停止").arg(name);
    case TitleShaderState::LastRunFailed: return QStringLiteral("%1 上次预热失败").arg(name);
    case TitleShaderState::ProfileChanged: return QStringLiteral("%1 的运行配置自上次预热后已更改").arg(name);
    case TitleShaderState::Unknown: break;
    }
    return {};
}

QString joinSentences(const QStringList& parts)
{
    if (parts.isEmpty())
        return {};
    if (parts.size() == 1)
        return parts.first() + QLatin1Char('.');
    return QStringList(parts.mid(0, parts.size() - 1)).join(QStringLiteral(", ")) + QStringLiteral("，以及 ") + parts.last() + QLatin1Char('.');
}

}

WarmupPage::WarmupPage(Services& services, QWidget* parent)
    : QWidget(parent)
    , m_s(services)
    , m_game(SettingsKit::dropdown({}, {}, 200))
    , m_runner(new RunsWithSelector(services))
    , m_start(new Button(QStringLiteral("开始预热"), Button::Variant::Primary, Button::Size::Large, QStringLiteral("bolt")))
    , m_banner(new Banner)
    , m_bannerTitle(new Label({}, Label::Style::Title))
    , m_bannerText(new Label({}, Label::Style::Small, Theme::Role::Text2))
    , m_stopGame(new Button(QStringLiteral("停止游戏"), Button::Variant::DangerSecondary, Button::Size::Small, QStringLiteral("stop")))
    , m_block(new ProgressBlock)
    , m_play(new Button({}, Button::Variant::Primary, Button::Size::Small, QStringLiteral("play")))
    , m_warm(new Button({}, Button::Variant::Primary, Button::Size::Small, QStringLiteral("bolt")))
    , m_resume(new Button({}, Button::Variant::Secondary, Button::Size::Small, QStringLiteral("bolt")))
    , m_log(new Button(QStringLiteral("打开日志"), Button::Variant::Secondary, Button::Size::Small, QStringLiteral("file")))
    , m_showLog(new Button(QStringLiteral("显示日志"), Button::Variant::Link, Button::Size::Tiny))
    , m_dismiss(new Button(QStringLiteral("关闭"), Button::Variant::Ghost, Button::Size::Small))
    , m_cancel(new Button(QStringLiteral("取消"), Button::Variant::Ghost, Button::Size::Small))
    , m_runs(nullptr)
{
    const PageScaffold page = makePageScaffold(this, QStringLiteral("着色器预热"));
    page.header->setSubtitle(QStringLiteral("使用游戏运行器预构建所有管线，避免首次运行时卡顿"));
    m_game->setFixedHeight(Metrics::PageAction);
    page.header->addAction(m_game);
    page.header->addAction(m_start);
    m_runner->setObjectName(QStringLiteral("warmupRunner"));
    page.content->addWidget(m_runner, 0, Qt::AlignLeft);
    m_runner->hide();

    auto* bh = new QHBoxLayout(m_banner);
    bh->setContentsMargins(58, 16, 20, 16);
    bh->setSpacing(16);
    auto* bt = new QVBoxLayout;
    bt->setSpacing(4);
    bt->addWidget(m_bannerTitle);
    m_bannerText->setWordWrap(true);
    bt->addWidget(m_bannerText);
    bh->addLayout(bt, 1);
    bh->addWidget(m_stopGame, 0, Qt::AlignVCenter);
    page.content->addWidget(m_banner);

    m_block->setActionText({});
    for (Button* b : {m_warm, m_play, m_resume, m_log, m_dismiss, m_cancel})
        m_block->addHeaderWidget(b);
    m_block->addNoteWidget(m_showLog);
    page.content->addWidget(m_block);

    auto* runsHead = makeSectionLabel(QStringLiteral("最近运行"), new Label(QStringLiteral("最近 20 条，由启动器保留"), Label::Style::Caption, Theme::Role::Text3));
    page.content->addSpacing(4);
    page.content->addWidget(runsHead);
    auto* runsHost = new QWidget;
    m_runs = new QGridLayout(runsHost);
    m_runs->setContentsMargins(0, 0, 0, 0);
    m_runs->setHorizontalSpacing(24);
    m_runs->setVerticalSpacing(0);
    page.content->addWidget(runsHost);
    page.content->addStretch(1);

    connect(m_start, &Button::clicked, this, [this] { start(false); });
    connect(m_warm, &Button::clicked, this, [this] { start(m_fullPass); });
    connect(m_resume, &Button::clicked, this, [this] { start(m_continueFull); });
    connect(m_play, &Button::clicked, this, [this] {
        if (auto* w = qobject_cast<MainWindow*>(window()))
            w->play(m_s.warmup.game());
    });
    for (Button* b : {m_log, m_showLog})
        connect(b, &Button::clicked, this, [] { QDesktopServices::openUrl(QUrl::fromLocalFile(WarmupController::logPath())); });
    connect(m_dismiss, &Button::clicked, this, [this] {
        m_dismissed = true;
        refresh();
    });
    connect(m_cancel, &Button::clicked, &m_s.warmup, &WarmupController::cancel);
    connect(m_stopGame, &Button::clicked, &m_s.emulator, &EmulatorController::stop);
    connect(m_game, &QComboBox::activated, this, [this] {
        if (!m_s.warmup.isActive())
            m_dismissed = true;
        refresh();
    });
    connect(m_game, &QComboBox::currentIndexChanged, this, [this] {
        const Game game = m_s.library.game(m_game->currentData().toString());
        m_runner->setGame(game);
        m_runner->setVisible(game.isValid());
    });
    connect(m_runner, &RunsWithSelector::manageRunners, this, [this] {
        if (auto* w = qobject_cast<MainWindow*>(window()))
            w->showPage(Page::Runners);
    });
    connect(&m_s.warmup, &WarmupController::stateChanged, this, [this](WarmupController::State st) {
        if (st == WarmupController::State::Running)
            m_dismissed = false;
        refresh();
        refreshRuns();
    });
    connect(&m_s.warmup, &WarmupController::progressChanged, this, [this] {
        refresh();
        refreshRuns();
    });
    connect(&m_s.gate, &ProcessGate::changed, this, &WarmupPage::refresh);
    connect(&m_s.runners, &RunnerManager::stateChanged, this, &WarmupPage::refresh);
    connect(&m_s.shaderCache, &ShaderCacheMonitor::changed, this, &WarmupPage::refresh);
    connect(&m_s.emulator, &EmulatorController::statsChanged, this, &WarmupPage::refresh);
    connect(&m_s.library, &Library::gamesChanged, this, [this] {
        refreshGames();
        refreshRuns();
    });
    connect(&m_s.covers, &CoverArtService::artChanged, this, &WarmupPage::refreshRuns);
    connect(&m_s.covers, &CoverArtService::artChanged, this, &WarmupPage::refreshGames);
    connect(&m_s.settings, &AppSettings::changed, this, [this](const QString& key) {
        if (key == QLatin1String(AppSettings::Key::RecentWarmups)) {
            refreshRuns();
            refresh();
        } else if (key == QLatin1String(AppSettings::Key::RunProfile) || key == QLatin1String(AppSettings::Key::GameOverrides)
                   || key == QLatin1String(AppSettings::Key::DefaultRunner) || key == QLatin1String(AppSettings::Key::XsemuWarmup)) {
            refresh();
        }
    });
    refreshGames();
    refresh();
    refreshRuns();
}

void WarmupPage::start(bool full)
{
    m_startError.clear();
    if (!m_s.warmup.start(full, m_s.library.game(m_game->currentData().toString()), &m_startError))
        refresh();
}

void WarmupPage::refreshGames()
{
    const QString current = m_game->currentData().toString();
    m_game->clear();
    m_game->setIconSize(QSize(14, 20));
    const qreal dpr = devicePixelRatioF();
    for (const Game& g : m_s.library.games()) {
        QPixmap cover(QSize(14, 20) * dpr);
        cover.setDevicePixelRatio(dpr);
        cover.fill(Qt::transparent);
        QPainter p(&cover);
        p.setRenderHint(QPainter::Antialiasing);
        CoverThumb::paint(p, QRectF(0, 0, 14, 20), m_s.art(g.titleId(), CoverCache::Kind::Grid), g.title(), 2);
        p.end();
        m_game->addItem(QIcon(cover), g.title(), g.titleId());
    }
    const int i = m_game->findData(current);
    if (i >= 0)
        m_game->setCurrentIndex(i);
    m_game->setVisible(m_game->count() > 0);
    refresh();
}

void WarmupPage::refresh()
{
    using State = WarmupController::State;
    const State st = m_s.warmup.state();
    const WarmupController::Progress pr = m_s.warmup.progress();
    const bool active = m_s.warmup.isActive();
    const bool gameHolds = m_s.gate.owner() == ProcessGate::Owner::Game;
    if (active || (st != State::Idle && !m_dismissed)) {
        const int i = m_game->findData(m_s.warmup.game().titleId());
        if (i >= 0)
            m_game->setCurrentIndex(i);
    }
    m_game->setEnabled(!active);
    m_runner->setEnabled(!active);
    const Game picked = m_s.library.game(m_game->currentData().toString());
    const QString pickedName = picked.isValid() ? picked.title() : QString();
    const QString cannot = active ? QString() : m_s.warmup.checkStart(picked);
    const RunnerSpec& pickedRunner = m_s.warmup.runnerFor(picked);
    const QString previousRunner = m_s.warmup.lastRun().value_or(WarmupRun{}).runnerId;
    const bool showResult = !active && st != State::Idle && !m_dismissed
                            && (previousRunner == pickedRunner.id || (previousRunner.isEmpty() && pickedRunner.isBuiltIn()));
    // Keep showing the running runner; otherwise follow the current selection.
    const QString runnerId = active ? pr.runnerId : pickedRunner.id;
    const RunnerSpec* runner = m_s.runners.spec(runnerId);
    if (runner && runner->isBuiltIn())
        runner = nullptr;

    // XSEmu's own warm-up turned off: one line instead of its buttons, banner and states
    if (!runner && !active && !m_s.settings.xsemuWarmup()) {
        m_start->hide();
        m_banner->hide();
        for (Button* b : {m_warm, m_play, m_resume, m_log, m_showLog, m_dismiss, m_cancel})
            b->hide();
        m_block->setVisible(true);
        m_block->setState(ProgressBlock::State::Idle);
        m_block->setFraction(-1);
        m_block->setColumns({});
        m_block->setTitle(cannot);
        m_block->setSubtitle({});
        m_block->setNote({});
        return;
    }
    m_start->show();
    const bool unsupported = runner && !runner->supportsPrecache() && !active;
    m_start->setEnabled(cannot.isEmpty() && !active && !unsupported);
    m_start->setText(active    ? (pr.runnerId.isEmpty() ? QStringLiteral("正在预热...") : QStringLiteral("预缓存中..."))
                     : unsupported ? QStringLiteral("不支持预缓存")
                                   : (runner ? QStringLiteral("开始预缓存") : QStringLiteral("开始预热")));
    m_start->setIconName(gameHolds ? QStringLiteral("lock") : QStringLiteral("bolt"));
    m_start->setToolTip(cannot);

    // the banner: a game holds the one XSEmu slot, or something else keeps the warm-up from starting
    const QString blocker = gameHolds ? QString() : (!m_startError.isEmpty() ? m_startError : cannot);
    const bool bannerShown = gameHolds || (!blocker.isEmpty() && !active);
    m_banner->setVisible(bannerShown);
    m_stopGame->setVisible(gameHolds);
    if (gameHolds) {
        const Game playing = m_s.emulator.game();
        const bool paused = m_s.emulator.state() == EmulatorController::State::Paused;
        const qint64 held = m_s.emulator.stats().heldBytes;
        m_bannerTitle->setText(QStringLiteral("预热等待 %1").arg(playing.title()));
        const QString holds = held > 0 ? QStringLiteral("%1 游戏仍占用 %2，且 XSEmu Core 一次只运行一个进程。").arg(paused ? QStringLiteral("paused") : QStringLiteral("running"), Format::gigabytes(held))
                                       : QStringLiteral("XSEmu Core 一次只运行一个进程。");
        m_bannerText->setText(holds + (pickedName.isEmpty() ? QStringLiteral("请先停止游戏，再进行预热。") : QStringLiteral("请先停止游戏，再预热 %1。").arg(pickedName)));
    } else if (bannerShown) {
        m_bannerTitle->setText(unsupported ? QStringLiteral("不支持预缓存") : QStringLiteral("预热无法启动"));
        m_bannerText->setText(blocker);
    }

    for (Button* b : {m_warm, m_play, m_resume, m_log, m_showLog, m_dismiss, m_cancel})
        b->hide();
    m_block->setNote({});
    const bool blockShown = !gameHolds && (active || showResult || picked.isValid() || m_game->count() == 0);
    m_block->setVisible(blockShown);
    if (!blockShown)
        return;
    if (runner) {
        refreshRunner(*runner, picked, showResult, cannot);
        return;
    }

    const QString game = m_s.warmup.game().title();
    const auto withGame = [&game](const QString& s) { return game.isEmpty() ? s : game + QStringLiteral(" · ") + s; };
    QList<ProgressBlock::Column> progressColumns{
        {QStringLiteral("完成"), QStringLiteral("%1 / %2").arg(Format::count(pr.done), Format::count(pr.total))},
        {QStringLiteral("速度"), QStringLiteral("%1 keys/s").arg(Format::count(qRound64(pr.keysPerS)))},
    };
    if (st == State::PausedForRam)
        progressColumns.append({QStringLiteral("剩余时间"), QStringLiteral("已暂停")});
    else if (pr.etaS)
        progressColumns.append({QStringLiteral("剩余时间"), Format::duration(*pr.etaS)});
    progressColumns.append({QStringLiteral("可用内存"), pr.ramFreeMb ? ramText(*pr.ramFreeMb) : QStringLiteral("未知")});
    progressColumns.append({QStringLiteral("超大型编译"), QString::number(pr.giantsCompiling)});

    if (st == State::Running) {
        m_block->setState(ProgressBlock::State::Running);
        m_block->setTitle(QStringLiteral("正在预热着色器"));
        m_block->setSubtitle(withGame(phaseText(pr)));
        m_block->setFraction(pr.phaseFraction());
        m_block->setColumns(progressColumns);
        m_cancel->setText(m_s.warmup.cancelRequested() ? QStringLiteral("正在取消...") : QStringLiteral("取消"));
        m_cancel->setEnabled(!m_s.warmup.cancelRequested());
        m_cancel->show();
        if (m_s.warmup.cancelRequested())
            m_block->setNote(QStringLiteral("不会开始新的编译。正在进行的编译会先完成，超大型着色器可能需要几分钟。"));
        return;
    }
    if (st == State::PausedForRam) {
        m_block->setState(ProgressBlock::State::Paused);
        m_block->setTitle(QStringLiteral("已在内存底线处暂停"));
        m_block->setSubtitle(withGame(phaseText(pr)));
        m_block->setFraction(pr.phaseFraction());
        m_block->setColumns(progressColumns);
        m_block->setColumnTone(int(progressColumns.size()) - 2, Theme::Role::Warning);
        const QString ram = pr.ramFreeMb ? QStringLiteral("可用内存降至 %1，低于 1 GB 底线。 ").arg(ramText(*pr.ramFreeMb)) : QStringLiteral("可用内存低于 1 GB 底线。 ");
        m_block->setNote(ram + QStringLiteral("内存释放后，编译会自动等待并继续；关闭其他应用有帮助。已完成的管线会保留。"));
        m_cancel->setText(m_s.warmup.cancelRequested() ? QStringLiteral("正在取消...") : QStringLiteral("取消"));
        m_cancel->setEnabled(!m_s.warmup.cancelRequested());
        m_cancel->show();
        return;
    }

    if (showResult) {
        WarmupRun fromProgress;
        fromProgress.done = pr.done;
        fromProgress.total = pr.total;
        fromProgress.failed = pr.failed;
        fromProgress.tookS = pr.elapsedS;
        const WarmupRun run = m_s.warmup.lastRun().value_or(fromProgress);
        const Game runGame = m_s.warmup.game();
        // Continue applies while the launcher knows what the pass left: not to a refusal that never
        // started one, not to a pass that finished, and not across a run profile change
        const auto resume = WarmupController::resumable(m_s.settings.recentWarmups(), m_s.settings.warmupInFlight(),
                                                        runGame.titleId(), QString(),
                                                        LaunchConfig::profileIdentity(m_s.settings, runGame.titleId()));
        const QString leftCount = run.left > 0 ? Format::count(run.left) : QString();
        const QString atOf = run.total > 0 && run.done <= run.total ? QStringLiteral("在 %1，共 %2").arg(Format::count(run.done), Format::count(run.total)) : game;
        // A failed build is not built: `done` counts what the pass settled with, failures included, so
        // take them out and built + left is the whole pass. Without a done line there is no honest
        // whole-pass count, so the phase position says where it stopped instead.
        const qint64 built = qMax<qint64>(0, run.done - run.failed);
        const QString sofar = run.left > 0 ? QStringLiteral("%1 已构建 · 还剩 %2").arg(Format::count(built), leftCount)
                            : run.left == 0 ? QStringLiteral("%1 已构建 · 无剩余").arg(Format::count(built))
                            : pr.total > 0  ? QStringLiteral("在 %1 停止于 %2 / %3").arg(WarmupController::phaseLabel(pr.phase).toLower(), Format::count(pr.done), Format::count(pr.total))
                                            : atOf;
        const double fraction = run.left > 0  ? fractionOf(built, built + run.left)
                              : run.left == 0 ? 1.0
                              : pr.total > 0  ? pr.phaseFraction()
                              : run.total > 0 && run.done <= run.total ? fractionOf(run.done, run.total)
                              : -1;
        const bool canPlay = runGame.isValid() && m_s.gate.isFree();
        // what an unfinished pass leaves behind: go on with the leftovers, play anyway, or build everything
        const auto unfinished = [&] {
            m_continueFull = resume ? resume->full : run.full;
            m_resume->setVariant(resume ? Button::Variant::Primary : Button::Variant::Secondary);
            m_resume->setText(resume ? QStringLiteral("继续") : QStringLiteral("重试"));
            m_resume->setToolTip(!resume ? QString()
                                 : !leftCount.isEmpty() ? QStringLiteral("构建本轮剩余的 %1 条管线。已构建的内容全部保留。").arg(leftCount)
                                                        : QStringLiteral("从本轮已构建的内容继续。已构建的内容全部保留。"));
            m_resume->show();
            m_fullPass = !run.full && st == State::StoppedPartWay;
            m_warm->setVisible(m_fullPass);
            m_warm->setText(QStringLiteral("完整一轮"));
            m_warm->setToolTip(QStringLiteral("所有无时间限制的管线，包括有时间限制的一轮所剩余的部分。"));
            m_warm->setEnabled(cannot.isEmpty());
            if (canPlay) {
                m_play->setVariant(Button::Variant::Secondary);
                m_play->setText(runGame.title().size() > 24 ? QStringLiteral("游玩") : QStringLiteral("游玩 %1").arg(runGame.title()));
                m_play->show();
            }
            // the log as a note-row link, so the header keeps room for Continue and Play
            if (QFileInfo::exists(WarmupController::logPath()))
                m_showLog->show();
            m_dismiss->show();
        };
        // what the pass kept, and what Continue would build from it
        const QString keeps = QStringLiteral("XSEmu Core 会保留其构建的每条管线。 ");
        const QString then = resume ? (leftCount.isEmpty() ? QStringLiteral("从本轮停止处继续。")
                                                           : QStringLiteral("继续仅构建剩余的 %1。").arg(leftCount))
                                    : (leftCount.isEmpty() ? QStringLiteral("不会重复构建。")
                                                           : QStringLiteral("剩余的 %1 会在游戏需要时重新构建。").arg(leftCount));
        switch (st) {
        case State::Finished: {
            m_block->setState(ProgressBlock::State::Finished);
            m_block->setTitle(QStringLiteral("预热完成"));
            m_block->setSubtitle(QStringLiteral("%2 中的 %1 条管线").arg(Format::count(run.done), Format::duration(qint64(run.tookS + 0.5))));
            m_block->setFraction(1.0);
            const double avg = run.tookS > 0 ? run.done / run.tookS : 0;
            m_block->setColumns({
                {QStringLiteral("完成"), builtOf(run.done, run.total)},
                {QStringLiteral("速度"), QStringLiteral("%1 keys/s avg").arg(Format::count(qRound64(avg)))},
                {QStringLiteral("剩余时间"), QStringLiteral("完成")},
                {QStringLiteral("可用内存"), pr.ramFreeMb ? Format::gigabytesFromMb(*pr.ramFreeMb) : QStringLiteral("未知")},
            });
            if (run.failed > 0)
                m_block->setNote(QStringLiteral("%1 条管线构建失败；游戏会在需要时自行编译。日志中列出了具体名称。").arg(Format::count(run.failed))
                                 + (resume ? QStringLiteral(" 继续会重试这些项目。") : QString()));
            m_fullPass = false;
            m_continueFull = resume && resume->full;
            if (resume) {
                m_resume->setVariant(Button::Variant::Secondary);
                m_resume->setText(QStringLiteral("继续"));
                m_resume->setToolTip(QStringLiteral("重试本轮无法构建的 %1 条管线。已构建的内容全部保留。").arg(leftCount));
                m_resume->show();
            }
            if (canPlay) {
                m_play->setVariant(Button::Variant::Primary);
                m_play->setText(runGame.title().size() > 24 ? QStringLiteral("游玩") : QStringLiteral("游玩 %1").arg(runGame.title()));
                m_play->show();
            }
            if (run.failed > 0)
                m_log->show();
            m_dismiss->show();
            return;
        }
        case State::Cancelled: {
            m_block->setState(ProgressBlock::State::Cancelled);
            m_block->setTitle(QStringLiteral("预热已取消"));
            m_block->setSubtitle(sofar);
            m_block->setFraction(fraction);
            m_block->setColumns({});
            m_block->setNote(keeps + then);
            unfinished();
            return;
        }
        case State::StoppedPartWay: {
            m_block->setState(ProgressBlock::State::Paused);
            m_block->setTitle(QStringLiteral("预热中途停止"));
            m_block->setSubtitle(sofar);
            m_block->setFraction(fraction);
            m_block->setColumns({});
            m_block->setNote((run.stoppedForRam ? QStringLiteral("可用内存持续低于 1 GB 底线；请关闭其他应用后继续。 ")
                                                : QStringLiteral("20 分钟预算已用尽，完整一轮没有时间限制。 "))
                             + keeps + then);
            unfinished();
            return;
        }
        case State::Failed: {
            m_block->setState(ProgressBlock::State::Failed);
            m_block->setTitle(QStringLiteral("预热失败"));
            m_block->setSubtitle(sofar);
            m_block->setFraction(fraction);
            m_block->setColumns({});
            const QString why = m_s.warmup.errorMessage().isEmpty() ? QString() : QStringLiteral(" ") + sentence(m_s.warmup.errorMessage());
            const QString code = QStringLiteral("XSEmu Core 以代码 %1 退出。").arg(Format::exitCode(run.exitCode));
            // a refusal before the pass started built nothing, so only the code and the reason are worth saying
            m_block->setNote(built > 0 ? code + QLatin1Char(' ') + keeps + then + why : code + why);
            unfinished();
            return;
        }
        default:
            break;
        }
    }

    // idle: what a warm-up would do for the picked game
    const ShaderCacheInfo& cache = m_s.shaderCache.snapshot();
    const QList<WarmupRun> recent = m_s.settings.recentWarmups();
    m_block->setState(ProgressBlock::State::Idle);
    m_block->setFraction(0);
    m_block->setColumns({});
    const TitleShaderState pickedState = picked.isValid() ? shownShaderState(m_s.settings, picked.titleId(), recent, cache) : TitleShaderState::Unknown;
    switch (pickedState) {
    case TitleShaderState::Ready:
        m_block->setTitle(QStringLiteral("%1 已预热").arg(pickedName));
        break;
    case TitleShaderState::LastRunIncomplete:
        m_block->setTitle(QStringLiteral("%1 上次预热中途停止").arg(pickedName));
        break;
    case TitleShaderState::LastRunFailed:
        m_block->setTitle(QStringLiteral("%1 上次预热失败").arg(pickedName));
        break;
    case TitleShaderState::ProfileChanged:
        m_block->setTitle(QStringLiteral("%1 的运行配置自上次预热后已更改").arg(pickedName));
        break;
    case TitleShaderState::NeverWarmed:
    case TitleShaderState::Unknown:
        m_block->setTitle(pickedName.isEmpty() ? QStringLiteral("预热着色器") : QStringLiteral("%1 需要预热").arg(pickedName));
        break;
    }
    QString lastRunText;
    for (const WarmupRun& r : recent) {
        if (picked.isValid() && r.titleId == picked.titleId()) {
            lastRunText = QStringLiteral("上次运行于 %1").arg(Format::ago(r.finishedAt).toLower());
            break;
        }
    }
    // a pass that stopped without finishing (or one the launcher did not see the end of) is what this
    // button runs again, and the leftovers are what it says it has
    const auto resume = WarmupController::resumable(recent, m_s.settings.warmupInFlight(), picked.titleId(), QString(),
                                                    LaunchConfig::profileIdentity(m_s.settings, picked.titleId()));
    if (resume) {
        lastRunText = resume->built >= 0 && resume->left > 0 ? QStringLiteral("%1 已构建 · 还剩 %2").arg(Format::count(resume->built), Format::count(resume->left))
                     : resume->built >= 0 && resume->left == 0 ? QStringLiteral("%1 已构建 · 无剩余").arg(Format::count(resume->built))
                     : resume->left > 0                       ? QStringLiteral("%1 剩余").arg(Format::count(resume->left))
                     : !resume->phase.isEmpty()               ? QStringLiteral("某一轮在 %1 停止").arg(WarmupController::phaseLabel(resume->phase).toLower())
                                                              : QStringLiteral("某一轮被中断");
    }
    m_block->setSubtitle(pickedState == TitleShaderState::NeverWarmed ? QStringLiteral("从未预热") : lastRunText);

    double built = 0, took = 0;
    for (const WarmupRun& r : recent) {
        if (r.result == WarmupRun::Result::Finished && r.tookS > 0) {
            built += r.done;
            took += r.tookS;
        }
    }
    QString note;
    if (cache.pipelines > 0) {
        note = QStringLiteral("已记录 %1 条管线").arg(Format::count(cache.pipelines));
        if (built > 0 && took > 0)
            note += QStringLiteral("，此电脑上约 %1").arg(Format::duration(qint64(cache.pipelines / (built / took) + 0.5)));
        note += QStringLiteral(". ");
    } else {
        note = QStringLiteral("XSEmu Core 会记录游戏构建的每条管线；游玩一次后，预热即可提前构建所有管线。 ");
    }
    QStringList others;
    for (const Game& g : m_s.library.games()) {
        if (g.titleId() == picked.titleId() || others.size() >= 3)
            continue;
        const QString s = stateSentence(g.title(), shownShaderState(m_s.settings, g.titleId(), recent, cache));
        if (!s.isEmpty())
            others << s;
    }
    m_block->setNote((note + joinSentences(others)).trimmed());
    const bool shortName = pickedName.isEmpty() || pickedName.size() > 24;
    m_warm->setText(resume ? (shortName ? QStringLiteral("继续") : QStringLiteral("继续 %1").arg(pickedName))
                           : (shortName ? QStringLiteral("预热") : QStringLiteral("预热 %1").arg(pickedName)));
    m_fullPass = resume && resume->full;
    m_warm->setEnabled(cannot.isEmpty());
    m_warm->setToolTip(!cannot.isEmpty() ? cannot
                       : resume        ? QStringLiteral("仅构建上一轮剩余的内容；已构建的内容全部保留。")
                                       : QString());
    m_warm->show();
}

void WarmupPage::refreshRunner(const RunnerSpec& spec, const Game& picked, bool showResult, const QString& cannot)
{
    using State = WarmupController::State;
    const State st = m_s.warmup.state();
    const WarmupController::Progress pr = m_s.warmup.progress();
    const QString version = QStringLiteral("%1 %2").arg(spec.name, spec.pinnedVersion()).trimmed();
    const auto joined = [](const QStringList& parts) {
        QStringList out;
        for (const QString& p : parts) {
            if (!p.isEmpty())
                out << p;
        }
        return out.join(QStringLiteral(" · "));
    };
    const QString freeRam = pr.ramFreeMb ? ramText(*pr.ramFreeMb) : QStringLiteral("未知");

    if (m_s.warmup.isActive()) {
        m_block->setState(ProgressBlock::State::Running);
        m_block->setTitle(QStringLiteral("正在使用 %1 预缓存着色器").arg(spec.name));
        const QString step = pr.stepCount > 1 ? QStringLiteral("%1，第 %2 步，共 %3").arg(pr.phase).arg(pr.step).arg(pr.stepCount) : pr.phase;
        m_block->setSubtitle(joined({m_s.warmup.game().title(), version, step}));
        m_block->setFraction(pr.total > 0 ? fractionOf(pr.done, pr.total) : -1);
        m_block->setColumns({
            {QStringLiteral("完成"), pr.total > 0      ? QStringLiteral("%1 / %2").arg(Format::count(pr.done), Format::count(pr.total))
                                     : pr.estimate > 0 ? QStringLiteral("%1 / about %2").arg(Format::count(pr.done), Format::count(pr.estimate))
                                                       : Format::count(pr.done)},
            {QStringLiteral("速度"), pr.keysPerS > 0 ? QStringLiteral("%1/s").arg(Format::count(qRound64(pr.keysPerS))) : QStringLiteral("测量中")},
            {QStringLiteral("剩余时间"), pr.etaS ? Format::duration(*pr.etaS) : QStringLiteral("未知")},
            {QStringLiteral("可用内存"), freeRam},
        });
        const bool gentle = pr.step > 0 && pr.step <= spec.precache.size() && spec.precache.at(pr.step - 1).cancel == RunnerSpec::PrecacheCancel::CloseStdin;
        m_block->setNote(!m_s.warmup.cancelRequested() ? QStringLiteral("%1 在后台运行，没有控制台窗口。XSEmu Core 读取其进度；输出写入日志文件夹。").arg(spec.name)
                         : gentle                      ? QStringLiteral("%1 会完成正在进行的管线，然后停止。").arg(spec.name)
                                                       : QStringLiteral("正在停止 %1。").arg(spec.name));
        m_cancel->setText(m_s.warmup.cancelRequested() ? QStringLiteral("正在取消...") : QStringLiteral("取消"));
        m_cancel->setEnabled(!m_s.warmup.cancelRequested());
        m_cancel->show();
        m_showLog->show();
        return;
    }

    if (showResult) {
        const WarmupRun run = m_s.warmup.lastRun().value_or(WarmupRun{});
        const bool comparable = run.total > 0 && run.done <= run.total;
        const QString at = QStringLiteral("在 %1，共 %2").arg(Format::count(run.done), Format::count(run.total));
        m_block->setColumns({});
        switch (st) {
        case State::Finished:
            if (run.result == WarmupRun::Result::NothingToBuild) {
                m_block->setState(ProgressBlock::State::Warning);
                m_block->setTitle(QStringLiteral("尚无构建内容"));
                m_block->setSubtitle(joined({m_s.warmup.game().title(), version}));
                m_block->setFraction(-1);
                m_block->setNote(run.message);
                m_continueFull = false;
                m_resume->setText(QStringLiteral("再次运行"));
                m_resume->show();
                m_log->setEnabled(QFileInfo::exists(WarmupController::logPath()));
                m_log->show();
                m_dismiss->show();
                return;
            }
            m_block->setState(ProgressBlock::State::Finished);
            if (run.total <= 0) {
                m_block->setTitle(QStringLiteral("尚无预缓存内容"));
                m_block->setSubtitle(joined({m_s.warmup.game().title(), version}));
                m_block->setFraction(1.0);
                m_block->setNote(spec.precacheNote);
            } else {
                m_block->setTitle(QStringLiteral("预缓存完成"));
                m_block->setSubtitle(QStringLiteral("%2 中的 %1 条管线（%3）").arg(Format::count(run.done), Format::duration(qint64(run.tookS + 0.5)), version));
                m_block->setFraction(1.0);
                m_block->setColumns({{QStringLiteral("完成"), builtOf(run.done, run.total)},
                                     {QStringLiteral("速度"), run.tookS > 0 ? QStringLiteral("%1/s avg").arg(Format::count(qRound64(run.done / run.tookS))) : QStringLiteral("未知")},
                                     {QStringLiteral("可用内存"), freeRam}});
                if (run.failed > 0)
                    m_block->setNote(QStringLiteral("%1 条管线构建失败；%2 会在游戏需要时构建它们。日志中列出了具体名称。").arg(Format::count(run.failed), spec.name));
                else if (!run.message.isEmpty())
                    m_block->setNote(run.message);
            }
            if (m_s.warmup.game().isValid() && m_s.gate.isFree()) {
                const QString name = m_s.warmup.game().title();
                m_play->setText(name.size() > 24 ? QStringLiteral("游玩") : QStringLiteral("游玩 %1").arg(name));
                m_play->show();
            }
            m_dismiss->show();
            return;
        case State::Failed:
            m_block->setState(ProgressBlock::State::Failed);
            m_block->setTitle(QStringLiteral("预缓存失败"));
            m_block->setSubtitle(joined({comparable ? at : m_s.warmup.game().title(), version}));
            m_block->setFraction(comparable ? fractionOf(run.done, run.total) : -1);
            m_block->setNote(QStringLiteral("%1 以代码 %2 退出。").arg(spec.name, Format::exitCode(run.exitCode))
                             + (run.message.isEmpty() ? QString() : QStringLiteral(" ") + sentence(run.message)));
            m_continueFull = false;
            m_resume->setText(QStringLiteral("重试"));
            m_resume->show();
            m_log->setEnabled(QFileInfo::exists(WarmupController::logPath()));
            m_log->show();
            return;
        default:
            m_block->setState(ProgressBlock::State::Cancelled);
            m_block->setTitle(QStringLiteral("预缓存已取消"));
            m_block->setSubtitle(joined({comparable ? at : m_s.warmup.game().title(), version}));
            m_block->setFraction(comparable ? fractionOf(run.done, run.total) : -1);
            m_block->setNote(QStringLiteral("%1 构建的内容保留在其自身缓存中。").arg(spec.name));
            m_continueFull = false;
            m_resume->setText(QStringLiteral("再次运行"));
            m_resume->show();
            m_dismiss->show();
            return;
        }
    }

    // idle: what a pre-cache would do for the picked game with its runner
    m_block->setState(ProgressBlock::State::Idle);
    m_block->setFraction(0);
    m_block->setColumns({});
    std::optional<WarmupRun> last;
    for (const WarmupRun& r : m_s.settings.recentWarmups()) {
        if (r.titleId == picked.titleId() && r.runnerId == spec.id) {
            last = r;
            break;
        }
    }
    const QString name = picked.title();
    if (last && last->result == WarmupRun::Result::Finished && last->total > 0)
        m_block->setTitle(QStringLiteral("%1 已用 %2 预缓存").arg(name, spec.name));
    else if (last && last->result == WarmupRun::Result::Failed)
        m_block->setTitle(QStringLiteral("%1 上次使用 %2 的预缓存失败").arg(name, spec.name));
    else if (last && last->result == WarmupRun::Result::NothingToBuild)
        m_block->setTitle(QStringLiteral("%1 上次使用 %2 的预缓存没有可构建的内容").arg(name, spec.name));
    else
        m_block->setTitle(QStringLiteral("%1 使用 %2 运行").arg(name, spec.name));
    m_block->setSubtitle(last ? QStringLiteral("上次运行于 %1").arg(Format::ago(last->finishedAt).toLower()) : version);
    m_block->setNote(!spec.supportsPrecache()                                                 ? spec.precacheUnsupportedReason()
                     : last && last->result == WarmupRun::Result::NothingToBuild && !last->message.isEmpty() ? last->message
                                                                                                             : spec.precacheNote);
    m_warm->setText(QStringLiteral("使用 %1 预缓存").arg(spec.name));
    m_fullPass = false;
    m_warm->setEnabled(cannot.isEmpty());
    m_warm->setToolTip(cannot);
    m_warm->setVisible(spec.supportsPrecache());
}

void WarmupPage::refreshRuns()
{
    while (QLayoutItem* item = m_runs->takeAt(0)) {
        delete item->widget();
        delete item;
    }
    QList<WarmupRun> runs = m_s.settings.recentWarmups();
    const bool active = m_s.warmup.isActive();
    if (runs.isEmpty() && !active) {
        m_runs->addWidget(new Label(QStringLiteral("尚无预热记录。"), Label::Style::Small, Theme::Role::Text3), 0, 0);
        return;
    }
    const QStringList heads = {QStringLiteral("游戏"), QStringLiteral("管线"), QStringLiteral("耗时"), QStringLiteral("结果"), QStringLiteral("当")};
    for (int c = 0; c < heads.size(); ++c) {
        auto* h = new Label(heads[c], Label::Style::Caption, Theme::Role::Text2);
        h->setFixedHeight(32);
        if (c == 1 || c == 2 || c == 4)
            h->setAlignment(Qt::AlignRight | Qt::AlignVCenter);
        m_runs->addWidget(h, 0, c);
    }
    m_runs->addWidget(new Rule, 1, 0, 1, heads.size());
    int row = 2;
    const auto addRow = [&](const QString& titleId, const QString& titleName, const QString& count, const QString& took, const RunResult& rr, const QString& when) {
        auto* nameCell = new QWidget;
        nameCell->setFixedHeight(47);
        auto* nh = new QHBoxLayout(nameCell);
        nh->setContentsMargins(0, 0, 0, 0);
        nh->setSpacing(10);
        auto* thumb = new CoverThumb(QSize(22, 30));
        thumb->setCover(titleId.isEmpty() ? QPixmap() : m_s.art(titleId, CoverCache::Kind::Grid), titleName);
        nh->addWidget(thumb);
        nh->addWidget(new Label(titleName.isEmpty() ? QStringLiteral("所有游戏") : titleName, Label::Style::BodyMedium), 1);
        m_runs->addWidget(nameCell, row, 0);
        auto* countLabel = new Label(count, Label::Style::Number, Theme::Role::Text2);
        countLabel->setAlignment(Qt::AlignRight | Qt::AlignVCenter);
        m_runs->addWidget(countLabel, row, 1);
        auto* tookLabel = new Label(took, Label::Style::Number, Theme::Role::Text2);
        tookLabel->setAlignment(Qt::AlignRight | Qt::AlignVCenter);
        m_runs->addWidget(tookLabel, row, 2);
        auto* resultCell = new QWidget;
        auto* rh = new QHBoxLayout(resultCell);
        rh->setContentsMargins(0, 0, 0, 0);
        rh->setSpacing(0);
        rh->addWidget(new Badge({}, rr.tone, Badge::Kind::Plain));
        rh->addWidget(new Label(rr.text, Label::Style::Small, toneText(rr.tone)));
        m_runs->addWidget(resultCell, row, 3, Qt::AlignLeft | Qt::AlignVCenter);
        auto* whenLabel = new Label(when, Label::Style::Small, Theme::Role::Text3);
        whenLabel->setAlignment(Qt::AlignRight | Qt::AlignVCenter);
        m_runs->addWidget(whenLabel, row, 4);
        m_runs->addWidget(new Rule, row + 1, 0, 1, heads.size());
        row += 2;
    };
    if (active) {
        const WarmupController::Progress pr = m_s.warmup.progress();
        const Game g = m_s.warmup.game();
        addRow(g.titleId(), g.title(), QStringLiteral("%1 / %2").arg(Format::count(pr.done), Format::count(pr.total)), Format::shortDuration(pr.elapsedS),
               {m_s.warmup.state() == WarmupController::State::PausedForRam ? QStringLiteral("已暂停 · 内存底线") : QStringLiteral("运行中"),
                m_s.warmup.state() == WarmupController::State::PausedForRam ? Theme::Tone::Warning : Theme::Tone::Accent},
               QStringLiteral("Now"));
    }
    for (const WarmupRun& run : runs)
        addRow(run.titleId, run.titleName, builtOf(run.done, run.total), Format::shortDuration(run.tookS), runResult(run), Format::ago(run.finishedAt));
    m_runs->setColumnStretch(0, 1);
}
