#pragma once

#include "common.hpp"
#include <map>

namespace cloudsync::configuration {
// Testable policy; discovery_root only changes the filesystem view used by tests.
// Returned paths always use the fnOS absolute /volN naming contract.
Json discover_shares(const Json& mount_table,
                     const std::map<std::string, std::string>& accounts,
                     const fs::path& discovery_root = "/");
void validate_previous_shares(const Json& current, const Json& previous);
void require_safe_directory(const fs::path& path);
std::string remount_options(const std::string& current_options);
void validate_submounts(const Json& mount_table, const fs::path& target);
} // namespace cloudsync::configuration
