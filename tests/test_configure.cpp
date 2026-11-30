#include "configure.hpp"

#include <cstdlib>
#include <functional>
#include <iostream>
#include <map>
#include <stdexcept>
#include <string>
#include <unistd.h>

using cloudsync::Json;
namespace fs = std::filesystem;
using namespace cloudsync::configuration;

namespace {
int checks = 0;
void check(bool condition, const char* description) {
    if (!condition) throw std::runtime_error(description);
    ++checks;
}
void rejects(const std::function<void()>& action, const char* description) {
    bool rejected = false;
    try { action(); } catch (const std::exception&) { rejected = true; }
    check(rejected, description);
}
Json volume(const std::string& name, const std::string& uuid, const std::string& type = "btrfs") {
    return Json::object{{"target", name}, {"fstype", type}, {"uuid", uuid}, {"fsroot", "/"}};
}
Json table(const Json::array& entries) { return Json::object{{"filesystems", entries}}; }

struct TemporaryDirectory {
    fs::path path;
    TemporaryDirectory() {
        char name[] = "/tmp/cloudsync-config-test-XXXXXX";
        const auto* made = ::mkdtemp(name);
        if (!made) throw std::runtime_error("mkdtemp failed");
        path = made;
    }
    ~TemporaryDirectory() { std::error_code error; fs::remove_all(path, error); }
};
} // namespace

int main() {
    try {
        TemporaryDirectory fixture;
        for (const auto* path : {"vol1/@team", "vol1/@appshare", "vol1/1000", "vol1/1001",
                                 "vol1/1002", "vol1/unrelated", "vol2/@team", "vol01/@team"})
            fs::create_directories(fixture.path / path);
        fs::create_directory_symlink(fixture.path / "vol1/@team", fixture.path / "vol1/1003");
        const std::map<std::string, std::string> accounts{{"1000", "alice"}, {"1001", "name.too.long.for.alias"},
                                                       {"1003", "linked"}};
        const auto base_table = table({volume("/vol1", "disk-a"), volume("/vol2", "disk-b", "xfs"),
                                       volume("/vol01", "ignored"), volume("/vol1/1000/nested", "nested-a")});
        const auto base = discover_shares(base_table, accounts, fixture.path);
        check(base.object_items().size() == 5, "Only fnOS recognized directories are exposed");
        check(base["vol1-user-alice"]["path"].string_value() == "/vol1/1000", "UID directories retain absolute logical paths");
        check(base["vol1-user-1001"]["path"].string_value() == "/vol1/1001", "Unsafe usernames fall back to UID");
        check(base["vol1-user-linked"].is_null(), "Symlinked user directories are omitted");
        check(base["vol1-user-1002"].is_null(), "Orphan UID directories are omitted");
        check(base["vol1-user-alice"]["nested"]["/nested"] == Json::array{"nested-a", "/"},
              "Nested volume identity is captured");
        validate_previous_shares(base, base);
        ++checks;

        auto missing = base.object_items();
        missing.erase("vol1-team");
        rejects([&] { validate_previous_shares(missing, base); }, "A missing previously mounted directory must abort startup");
        auto changed_uuid_table = table({volume("/vol1", "replacement"), volume("/vol2", "disk-b", "xfs"),
                                        volume("/vol1/1000/nested", "nested-a")});
        rejects([&] { validate_previous_shares(discover_shares(changed_uuid_table, accounts, fixture.path), base); },
                "Replacement filesystem UUID must abort startup");
        auto changed_nested_table = table({volume("/vol1", "disk-a"), volume("/vol2", "disk-b", "xfs"),
                                          volume("/vol1/1000/nested", "nested-b")});
        rejects([&] { validate_previous_shares(discover_shares(changed_nested_table, accounts, fixture.path), base); },
                "Replacement nested filesystem must abort startup");
        auto missing_nested_table = table({volume("/vol1", "disk-a"), volume("/vol2", "disk-b", "xfs")});
        rejects([&] { validate_previous_shares(discover_shares(missing_nested_table, accounts, fixture.path), base); },
                "A missing nested mount must abort startup");
        auto changed_root = base.object_items();
        auto old_account = changed_root.at("vol1-user-alice").object_items();
        old_account["nested"] = Json::object{{"/nested", Json::array{"nested-a", "/other-subvolume"}}};
        changed_root["vol1-user-alice"] = old_account;
        rejects([&] { validate_previous_shares(changed_root, base); }, "Changed nested subvolume root must abort startup");
        auto addition = base.object_items();
        addition["vol3-team"] = Json::object{{"path", "/vol3/@team"}, {"uuid", "new"}, {"nested", Json::object{}}};
        validate_previous_shares(addition, base);
        ++checks;
        rejects([&] { validate_previous_shares(base, Json::array{}); }, "Malformed stored mappings must fail closed");
        rejects([&] { discover_shares(table({volume("/vol1", "")}), accounts, fixture.path); }, "Unidentified mounted volume must fail closed");
        rejects([&] { discover_shares(Json::object{}, accounts, fixture.path); }, "Malformed findmnt output must fail closed");
        rejects([&] { discover_shares(table({volume("/vol1", "disk-a"), volume("/vol1", "disk-a")}), accounts, fixture.path); },
                "Ambiguous duplicate mount targets must fail closed");

        require_safe_directory(fixture.path / "vol1/@team");
        ++checks;
        rejects([&] { require_safe_directory(fixture.path / "vol1/1003"); }, "Bind source symlinks are forbidden");
        rejects([&] { require_safe_directory(fixture.path / "vol1/1003/.."); }, "Symlink parent traversal is forbidden");
        rejects([&] { require_safe_directory(fixture.path / "vol1/missing"); }, "Disappeared bind sources must abort startup");
        rejects([&] { require_safe_directory("."); }, "Relative bind sources are forbidden");
        check(remount_options("ro,nosuid,nodev") == "remount,bind,nosuid,nodev,noexec,ro", "Readonly submounts stay readonly");
        check(remount_options("rw,relatime") == "remount,bind,nosuid,nodev,noexec", "Writable roots retain requested write semantics");
        check(remount_options("errors=remount-ro,rw") == "remount,bind,nosuid,nodev,noexec", "Readonly detection matches complete mount options");
        const fs::path target = "/application/root/volume1/data";
        const auto valid_subtree = table({Json::object{{"target", target.string()}, {"vfs-options", "rw"}},
                                          Json::object{{"target", target.string() + "/nested"}, {"vfs-options", "ro"}}});
        validate_submounts(valid_subtree, target);
        ++checks;
        rejects([&] { validate_submounts(table({}), target); }, "Empty subtree must not silently succeed");
        rejects([&] { validate_submounts(table({Json::object{{"target", "/host"}, {"vfs-options", "rw"}}}), target); },
                "Unexpected external mount target must not be remounted");
        rejects([&] { validate_submounts(table({Json::object{{"target", target.string() + "/nested"}, {"vfs-options", "ro"}}}), target); },
                "Subtree must include bind mount root");
        rejects([&] { validate_submounts(table({Json::object{{"target", target.string()}, {"vfs-options", "rw"}},
                                               Json::object{{"target", target.string() + "/../elsewhere"}, {"vfs-options", "rw"}}}), target); },
                "Parent traversal cannot escape recursive remount bounds");
        std::cout << "configure policy: " << checks << " checks passed\n";
        return 0;
    } catch (const std::exception& error) {
        std::cerr << "configure test failed: " << error.what() << '\n';
        return 1;
    }
}
