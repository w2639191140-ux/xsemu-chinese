#pragma once

#include "Runner.h"

#include <QJsonObject>
#include <optional>

namespace CustomRunner {

QString githubRepo(const QString& url);
bool matchesVictory(const QJsonObject& tree, bool* needsTables);
std::optional<RunnerSpec> victory(const QString& repo, const QJsonObject& source);
bool isWindowsExecutable(const QString& path);

}
