#include "configure.hpp"

#include <algorithm>
#include <cerrno>
#include <chrono>
#include <fcntl.h>
#include <iostream>
#include <limits>
#include <map>
#include <pwd.h>
#include <regex>
#include <sstream>
#include <string>
#include <sys/stat.h>
#include <thread>
#include <unistd.h>

namespace cloudsync {
namespace {
constexpr const char* application_account = "cloudsync-admin";

const Json::array& mounts(const Json& table) {
    if (!table.is_object() || !table["filesystems"].is_array())
        throw std::runtime_error("findmnt returned an invalid mount table");
    for (const auto& mount : table["filesystems"].array_items()) {
        if (!mount.is_object() || !mount["target"].is_string() ||
            mount["target"].string_value().empty() ||
            mount["target"].string_value().front() != '/')
            throw std::runtime_error("findmnt returned an invalid mount target");
    }
    return table["filesystems"].array_items();
}

bool begins(const std::string& text, const std::string& prefix) {
    return text.compare(0, prefix.size(), prefix) == 0;
}

Json command_json(const std::vector<std::string>& arguments) {
    const auto result = run(arguments);
    if (result.exit_code != 0)
        throw std::runtime_error("Unable to inspect fnOS mount information");
    return parse_json(result.output);
}

Json mount_table() {
    return command_json({"/usr/bin/findmnt", "--json", "--list", "--uniq", "--output",
                         "TARGET,FSTYPE,UUID,FSROOT"});
}

std::map<std::string, std::string> host_accounts() {
    std::map<std::string, std::string> result;
    ::setpwent();
    while (const auto* account = ::getpwent())
        result[std::to_string(account->pw_uid)] = account->pw_name;
    ::endpwent();
    return result;
}

ProcessResult native(const fs::path& root, const std::vector<std::string>& arguments,
                     bool required = true) {
    if (arguments.empty()) throw std::runtime_error("Empty native configuration command");
    std::vector<std::string> command{
        "/usr/bin/env", "-i", "PATH=/usr/bin:/usr/sbin:/usr/syno/bin:/usr/syno/sbin",
        "chroot", root.string()};
    command.insert(command.end(), arguments.begin(), arguments.end());
    auto result = run(command);
    if (required && result.exit_code != 0) {
        // Neither command arguments nor command output are safe to log: synouser
        // receives the generated password on its supported command-line interface.
        throw std::runtime_error("Native configuration failed: " +
                                 fs::path(arguments.front()).filename().string() +
                                 " exit=" + std::to_string(result.exit_code));
    }
    return result;
}

void create_directory(const fs::path& path, mode_t mode) {
    if (::mkdir(path.c_str(), mode) != 0 && errno != EEXIST)
        throw std::runtime_error("Unable to create application directory");
    configuration::require_safe_directory(path);
}

fs::path register_share(const fs::path& root, const std::string& name) {
    static const std::regex safe_name("[a-zA-Z0-9_-]{1,128}");
    if (!std::regex_match(name, safe_name))
        throw std::runtime_error("Invalid generated application share name");
    const fs::path target = root / "volume1" / name;
    if (fs::is_symlink(fs::symlink_status(target)))
        throw std::runtime_error("Invalid application volume directory");
    if (native(root, {"/usr/syno/sbin/synoshare", "--get", name}, false).exit_code != 0)
        native(root, {"/usr/syno/sbin/synoshare", "--add", name, "fnOS storage",
                      "/volume1/" + name, "", "", "", "1", "0"});
    create_directory(target, 0755);
    native(root, {"/usr/syno/sbin/synoshare", "--setuser", name, "RW", "+", application_account});
    return target;
}

void mount_share(const fs::path& source, const fs::path& target) {
    configuration::require_safe_directory(source);
    configuration::require_safe_directory(target);
    struct stat before{};
    if (::stat(source.c_str(), &before) != 0)
        throw std::runtime_error("Unable to identify fnOS directory before mount");
    run_required({"/usr/bin/mount", "--rbind", source.string(), target.string()});
    struct stat after{};
    if (::stat(source.c_str(), &after) != 0 ||
        before.st_dev != after.st_dev || before.st_ino != after.st_ino)
        throw std::runtime_error("The fnOS directory changed while being attached");
    const auto subtree = command_json({"/usr/bin/findmnt", "--json", "--submounts",
                                      "--list", "--output", "TARGET,VFS-OPTIONS",
                                      "--mountpoint", target.string()});
    configuration::validate_submounts(subtree, target);
    for (const auto& node : mounts(subtree)) {
        run_required({"/usr/bin/mount", "-o",
                      configuration::remount_options(node["vfs-options"].string_value()),
                      node["target"].string_value()});
    }
}

std::vector<std::string> split(const std::string& text, char delimiter) {
    std::vector<std::string> values;
    std::string value;
    std::istringstream input(text);
    while (std::getline(input, value, delimiter)) values.push_back(value);
    return values;
}

std::vector<std::string> internal_account(const fs::path& root) {
    const auto content = read_file(root / "etc/passwd");
    std::istringstream records(content);
    std::string line;
    const std::string prefix = std::string(application_account) + ':';
    while (std::getline(records, line)) {
        if (begins(line, prefix)) {
            const auto fields = split(line, ':');
            if (fields.size() < 4) throw std::runtime_error("Invalid native account record");
            return fields;
        }
    }
    return {};
}

template <typename T>
T identity_number(const std::string& value) {
    if (value.empty() || value.find_first_not_of("0123456789") != std::string::npos)
        throw std::runtime_error("Invalid native account identity");
    std::size_t consumed = 0;
    const auto number = std::stoull(value, &consumed);
    if (consumed != value.size() || number > std::numeric_limits<T>::max())
        throw std::runtime_error("Invalid native account identity");
    return static_cast<T>(number);
}

class TransportError : public std::runtime_error {
public:
    TransportError() : std::runtime_error("Native management listener is unavailable") {}
};

Json request(const std::string& api, int version, const std::string& method,
             Headers parameters = {}, const Headers& authentication = {}) {
    Headers fields{{"api", api}, {"version", std::to_string(version)}, {"method", method}};
    fields.insert(fields.end(), parameters.begin(), parameters.end());
    const auto query = form_encode(authentication);
    HttpResponse response;
    try {
        response = http_request("POST", "/webapi/entry.cgi" +
                                (query.empty() ? "" : "?" + query), form_encode(fields),
                                {{"Content-Type", "application/x-www-form-urlencoded"},
                                 {"User-Agent", "Cloud Sync fnOS configuration"}}, 15132, 20);
    } catch (const std::exception&) {
        throw TransportError();
    }
    Json result;
    try {
        result = parse_json(response.body);
    } catch (const std::exception&) {
        throw std::runtime_error("Native API returned invalid JSON: " + api + '.' + method +
                                 " HTTP " + std::to_string(response.status));
    }
    if (response.status != 200 || !result.is_object() || !result["success"].bool_value()) {
        const auto& code = result["error"]["code"];
        throw std::runtime_error("Native API configuration failed: " + api +
                                 " code=" + (code.is_number() ? std::to_string(code.int_value()) : "unknown"));
    }
    return result["data"];
}

void write_password(const fs::path& path, const std::string& password) {
    const int fd = ::open(path.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
    if (fd < 0) throw std::runtime_error("Unable to create private SSO credential handoff");
    bool ok = true;
    std::size_t offset = 0;
    while (offset < password.size()) {
        const auto count = ::write(fd, password.data() + offset, password.size() - offset);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0) { ok = false; break; }
        offset += static_cast<std::size_t>(count);
    }
    if (ok && ::fsync(fd) != 0) ok = false;
    if (::close(fd) != 0) ok = false;
    if (!ok) {
        ::unlink(path.c_str());
        throw std::runtime_error("Unable to write private SSO credential handoff");
    }
}
} // namespace

namespace configuration {
Json discover_shares(const Json& table, const std::map<std::string, std::string>& accounts,
                     const fs::path& discovery_root) {
    static const std::regex volume_pattern("/vol[1-9][0-9]*");
    static const std::regex account_pattern("[a-zA-Z0-9_-]{1,16}");
    const auto& all_mounts = mounts(table);
    Json::object result;
    for (const auto& mount : all_mounts) {
        const auto& volume = mount["target"].string_value();
        const auto& type = mount["fstype"].string_value();
        if (!std::regex_match(volume, volume_pattern) ||
            (type != "btrfs" && type != "ext4" && type != "xfs")) continue;
        if (!mount["uuid"].is_string() || mount["uuid"].string_value().empty())
            throw std::runtime_error("fnOS data volume has no filesystem UUID");
        const fs::path physical_volume = discovery_root / fs::path(volume).relative_path();
        std::vector<fs::path> children;
        for (const auto& child : fs::directory_iterator(physical_volume)) children.push_back(child.path());
        std::sort(children.begin(), children.end());
        for (const auto& child : children) {
            const auto status = fs::symlink_status(child);
            if (fs::is_symlink(status) || !fs::is_directory(status)) continue;
            const auto leaf = child.filename().string();
            std::string name;
            if (leaf == "@team") name = "team";
            if (leaf == "@appshare") name = "apps";
            const auto account = accounts.find(leaf);
            if (!leaf.empty() && leaf.find_first_not_of("0123456789") == std::string::npos &&
                account != accounts.end())
                name = "user-" + (std::regex_match(account->second, account_pattern) ? account->second : leaf);
            if (name.empty()) continue;
            const std::string source = volume + '/' + leaf;
            Json::object nested;
            for (const auto& entry : all_mounts) {
                const auto& target = entry["target"].string_value();
                if (begins(target, source + '/'))
                    nested[target.substr(source.size())] = Json::array{entry["uuid"], entry["fsroot"]};
            }
            const std::string alias = fs::path(volume).filename().string() + '-' + name;
            if (result.count(alias))
                throw std::runtime_error("Duplicate fnOS storage alias");
            result[alias] = Json::object{{"path", source}, {"uuid", mount["uuid"]}, {"nested", nested}};
        }
    }
    return result;
}

void validate_previous_shares(const Json& current, const Json& previous) {
    if (!current.is_object() || !previous.is_object())
        throw std::runtime_error("Invalid saved fnOS storage mapping");
    for (const auto& item : previous.object_items()) {
        const auto found = current.object_items().find(item.first);
        if (found == current.object_items().end() || found->second != item.second)
            throw std::runtime_error("A previously registered fnOS directory or data volume is missing or has changed");
    }
}

void require_safe_directory(const fs::path& path) {
    if (!path.is_absolute() || path != path.lexically_normal() ||
        fs::canonical(path) != path || !fs::is_directory(path))
        throw std::runtime_error("The fnOS directory changed before it could be attached");
}

std::string remount_options(const std::string& current_options) {
    std::string result = "remount,bind,nosuid,nodev,noexec";
    std::istringstream options(current_options);
    std::string option;
    while (std::getline(options, option, ',')) {
        if (option == "ro") { result += ",ro"; break; }
    }
    return result;
}

void validate_submounts(const Json& table, const fs::path& target) {
    const auto& entries = mounts(table);
    if (entries.empty()) throw std::runtime_error("Bind mount was not found in the mount table");
    bool includes_root = false;
    for (const auto& entry : entries) {
        const auto& path = entry["target"].string_value();
        if (!entry["vfs-options"].is_string() ||
            fs::path(path).lexically_normal() != fs::path(path) ||
            (path != target.string() && !begins(path, target.string() + '/')))
            throw std::runtime_error("Unexpected filesystem in recursive mount result");
        if (path == target.string()) includes_root = true;
    }
    if (!includes_root) throw std::runtime_error("Recursive mount result omitted its root");
}
} // namespace configuration

int configure_main(int argc, char** argv) {
    if (argc != 4) throw std::runtime_error("Usage: cloudsync-native configure ROOT STATE SHARE");
    if (::geteuid() != 0) throw std::runtime_error("Configuration requires the fnOS application service user");
    const fs::path root = fs::absolute(argv[1]).lexically_normal();
    const fs::path state = fs::absolute(argv[2]).lexically_normal();
    const fs::path app_share = fs::absolute(argv[3]).lexically_normal();
    configuration::require_safe_directory(root);
    configuration::require_safe_directory(state);
    configuration::require_safe_directory(app_share);
    if (!owner_uid(state / "owner"))
        throw std::runtime_error("Cloud Sync owner file must identify a current fnOS administrator");
    fs::current_path(root / "run");

    const auto accounts = host_accounts();
    const auto shares = configuration::discover_shares(mount_table(), accounts);
    const auto previous_path = state / "fnos-storage.json";
    const bool has_previous = fs::exists(previous_path);
    if (has_previous) configuration::validate_previous_shares(shares, parse_json(read_file(previous_path)));

    const std::string password = "Aa1!" + random_token();
    if (internal_account(root).empty())
        native(root, {"/usr/syno/sbin/synouser", "--add", application_account, password,
                      "Cloud Sync administrator", "0", "", "0"});
    else
        native(root, {"/usr/syno/sbin/synouser", "--setpw", application_account, password});
    native(root, {"/usr/syno/sbin/synogroup", "--memberadd", "administrators", application_account}, false);
    const auto group = native(root, {"/usr/syno/sbin/synogroup", "--get", "administrators"});
    if (group.output.find(std::string("[") + application_account + ']') == std::string::npos)
        throw std::runtime_error("Native application administrator membership failed");

    const auto database = root / "usr/syno/etc/synoshare.db";
    const auto backup = state / "synoshare.before-fnos-storage.db";
    if (!fs::exists(database)) native(root, {"/usr/syno/bin/cloudsync-share-init"});
    else if (!has_previous && !fs::exists(backup)) {
        fs::copy_file(database, backup);
        if (::chmod(backup.c_str(), 0600) != 0)
            throw std::runtime_error("Unable to protect the original share database backup");
    }
    const auto account = internal_account(root);
    if (account.empty()) throw std::runtime_error("Native application account was not created");
    const auto data = app_share / "data";
    if (!fs::exists(data)) {
        if (::mkdir(data.c_str(), 0750) != 0)
            throw std::runtime_error("Unable to create application data directory");
        if (::chown(data.c_str(), identity_number<uid_t>(account[2]), identity_number<gid_t>(account[3])) != 0)
            throw std::runtime_error("Unable to set the new application directory owner");
    }

    // Detect topology changes during account provisioning, before exposing any data.
    const auto refreshed = configuration::discover_shares(mount_table(), accounts);
    if (refreshed != shares)
        throw std::runtime_error("fnOS storage topology changed during configuration");
    mount_share(data, register_share(root, "data"));
    std::map<std::string, fs::path> targets;
    for (const auto& share : shares.object_items()) targets.emplace(share.first, register_share(root, share.first));
    for (const auto& share : shares.object_items())
        mount_share(share.second["path"].string_value(), targets.at(share.first));
    write_atomic(previous_path, shares.dump() + '\n');
    std::cout << "fnos_data_roots_ready=" << shares.object_items().size() << '\n';

    Json session;
    bool ready = false;
    for (int attempt = 0; attempt < 50; ++attempt) {
        try {
            session = request("SYNO.API.Auth", 6, "login", {
                {"account", application_account}, {"passwd", password}, {"session", "webui"},
                {"format", "sid"}, {"enable_syno_token", "yes"}});
            ready = true;
            break;
        } catch (const TransportError&) {
            if (attempt != 49) std::this_thread::sleep_for(std::chrono::milliseconds(100));
        }
    }
    if (!ready) throw std::runtime_error("Native management listener did not become ready");
    if (!session["sid"].is_string() || session["sid"].string_value().empty() ||
        !session["synotoken"].is_string() || session["synotoken"].string_value().empty())
        throw std::runtime_error("Native authentication response omitted session credentials");
    const Headers authentication{{"_sid", session["sid"].string_value()}, {"SynoToken", session["synotoken"].string_value()}};
    const auto logout = [&] {
        try { request("SYNO.API.Auth", 6, "logout", {}, authentication); }
        catch (const std::exception&) { std::cerr << "Native bootstrap session logout did not return success.\n"; }
    };
    try {
        Json::array rules;
        for (const auto* app : {"SYNO.Desktop", "SYNO.SDS.DSCloudSync.Instance"})
            rules.emplace_back(Json::object{{"entity_type", "user"}, {"entity_name", application_account},
                                           {"app_id", app}, {"allow_ip", Json::array{"0.0.0.0/0", "::/0"}}});
        request("SYNO.Core.AppPriv.Rule", 1, "set", {{"rules", Json(rules).dump()}}, authentication);
        request("SYNO.Core.QuickStart.Info", 1, "hide_welcome", {{"welcome_upgrade_step", "false"}}, authentication);
    } catch (...) {
        logout();
        throw;
    }
    logout();
    write_password(root / "run/.cloudsync-sso-password", password);
    fs::remove(state / "bootstrap.password");
    fs::remove(state / "bootstrap.password.pending");
    std::cout << "native_application_account_and_share_ready=yes\n";
    return 0;
}
} // namespace cloudsync
