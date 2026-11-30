#include "common.hpp"

#include <algorithm>
#include <cerrno>
#include <cstring>
#include <fcntl.h>
#include <fstream>
#include <iostream>
#include <set>
#include <signal.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <thread>
#include <unistd.h>

namespace cloudsync {
namespace {
volatile sig_atomic_t stopping = 0;
void on_signal(int) { stopping = 1; }
constexpr const char* native_path = "PATH=/usr/bin:/usr/sbin:/usr/syno/bin:/usr/syno/sbin";

void directory(const fs::path& path, mode_t mode = 0755) {
    if (fs::is_symlink(fs::symlink_status(path))) throw std::runtime_error("directory cannot be a symlink");
    std::vector<fs::path> missing;
    auto parent = path;
    while (!parent.empty() && !fs::exists(parent)) {
        missing.push_back(parent);
        parent = parent.parent_path();
    }
    for (auto it = missing.rbegin(); it != missing.rend(); ++it) {
        if (::mkdir(it->c_str(), 0755) != 0 && errno != EEXIST)
            throw std::runtime_error("cannot create runtime directory");
        if (fs::is_symlink(fs::symlink_status(*it)) || ::chmod(it->c_str(), 0755) != 0)
            throw std::runtime_error("cannot initialise runtime directory");
    }
    if (::chmod(path.c_str(), mode) != 0) throw std::runtime_error("cannot set directory permissions");
}
void touch(const fs::path& path, mode_t mode = 0644) {
    int fd = ::open(path.c_str(), O_WRONLY | O_CREAT | O_NOFOLLOW | O_CLOEXEC, mode);
    if (fd < 0) throw std::runtime_error("cannot create runtime marker");
    struct stat info{};
    const bool valid = ::fstat(fd, &info) == 0 && S_ISREG(info.st_mode);
    ::close(fd);
    if (!valid) throw std::runtime_error("runtime marker must be a regular file");
}
void install_file(const fs::path& source, const fs::path& target, mode_t mode = 0644) {
    directory(target.parent_path());
    try {
        write_atomic(target, read_file(source, 32 * 1024 * 1024), mode);
    } catch (const std::exception& error) {
        throw std::runtime_error("cannot install " + target.filename().string() + ": " + error.what());
    }
}
void link_to(const fs::path& target, const fs::path& link) {
    auto info = fs::symlink_status(link);
    if (fs::is_directory(info)) throw std::runtime_error("refusing to replace runtime directory");
    fs::remove(link);
    fs::create_symlink(target, link);
}
std::vector<std::string> dsm_argv(const fs::path& root, const std::vector<std::string>& args) {
    std::vector<std::string> result{"/usr/bin/env", "-i", native_path, "/usr/sbin/chroot", root.string()};
    result.insert(result.end(), args.begin(), args.end());
    return result;
}
pid_t spawn(const std::vector<std::string>& args, bool quiet = false) {
    std::vector<char*> pointers;
    for (const auto& arg : args) pointers.push_back(const_cast<char*>(arg.c_str()));
    pointers.push_back(nullptr);
    auto pid = ::fork();
    if (pid < 0) throw std::runtime_error("cannot start runtime process");
    if (pid == 0) {
        ::signal(SIGTERM, SIG_DFL); ::signal(SIGINT, SIG_DFL);
        int null = ::open("/dev/null", O_RDWR);
        if (null < 0 || ::dup2(null, STDIN_FILENO) < 0) _exit(126);
        if (quiet && (::dup2(null, STDOUT_FILENO) < 0 || ::dup2(null, STDERR_FILENO) < 0)) _exit(126);
        if (null > 2) ::close(null);
        ::execvp(pointers[0], pointers.data());
        _exit(127);
    }
    return pid;
}
void dsm(const fs::path& root, const std::vector<std::string>& args, int timeout = 30) {
    // Vendor launchers may daemonise and keep stdout open. Wait only for the
    // launcher, never for EOF on a pipe inherited by its background descendants.
    const auto child = spawn(dsm_argv(root, args));
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(timeout);
    int status = 0;
    for (;;) {
        const auto waited = ::waitpid(child, &status, WNOHANG);
        if (waited == child) break;
        if (waited < 0 && errno != EINTR) throw std::runtime_error("vendor launcher wait failed");
        if (std::chrono::steady_clock::now() >= deadline) {
            ::kill(child, SIGKILL);
            while (::waitpid(child, &status, 0) < 0 && errno == EINTR) {}
            throw std::runtime_error("vendor launcher deadline exceeded");
        }
        std::this_thread::sleep_for(std::chrono::milliseconds(50));
    }
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0)
        throw std::runtime_error("vendor launcher failed: " + fs::path(args.front()).filename().string());
}
bool socket_exists(const fs::path& path) {
    struct stat info{};
    return ::lstat(path.c_str(), &info) == 0 && S_ISSOCK(info.st_mode);
}
void wait_sockets(const std::vector<fs::path>& paths, const std::set<pid_t>& children) {
    for (int attempt = 0; attempt < 100; ++attempt) {
        if (stopping) throw std::runtime_error("startup interrupted");
        for (pid_t pid : children) {
            int status = 0;
            if (::waitpid(pid, &status, WNOHANG) == pid) throw std::runtime_error("runtime process exited during startup");
        }
        if (std::all_of(paths.begin(), paths.end(), socket_exists)) return;
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
    }
    throw std::runtime_error("runtime sockets did not become ready");
}
void notify_ready() {
    const char* endpoint = ::getenv("NOTIFY_SOCKET");
    if (!endpoint || !*endpoint) throw std::runtime_error("runtime requires a systemd notify service");
    sockaddr_un address{};
    address.sun_family = AF_UNIX;
    auto length = std::strlen(endpoint);
    if (length >= sizeof(address.sun_path)) throw std::runtime_error("invalid systemd notify endpoint");
    std::memcpy(address.sun_path, endpoint, length + 1);
    socklen_t size = static_cast<socklen_t>(offsetof(sockaddr_un, sun_path) + length + 1);
    if (*endpoint == '@') { address.sun_path[0] = '\0'; --size; }
    int fd = ::socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (fd < 0) throw std::runtime_error("cannot create systemd notify socket");
    constexpr const char* message = "READY=1\nSTATUS=Cloud Sync runtime ready";
    auto sent = ::sendto(fd, message, std::strlen(message), MSG_NOSIGNAL,
                         reinterpret_cast<sockaddr*>(&address), size);
    ::close(fd);
    if (sent != static_cast<ssize_t>(std::strlen(message))) throw std::runtime_error("systemd readiness notification failed");
}
void private_state(const fs::path& state) {
    struct stat info{};
    if (::lstat(state.c_str(), &info) != 0 || !S_ISDIR(info.st_mode) || info.st_uid != 0 ||
        (info.st_mode & 0077)) throw std::runtime_error("state directory must be private and root-owned");
}
void migrate_legacy(const fs::path& share, const fs::path& state) {
    const auto legacy = share / ".cloudsync-native";
    if (fs::exists(legacy) || fs::is_symlink(legacy)) {
        private_state(legacy);
        for (const char* name : {"rootfs", "rootfs.previous", "runtime-version", "bootstrap.password", "startup.log",
                                 "bootstrap.password.pending"}) {
            if (fs::exists(legacy / name) && !fs::exists(state / name))
                run_required({"mv", "--", (legacy / name).string(), (state / name).string()}, 180);
        }
        fs::remove(legacy / "ready");
        fs::remove(legacy / "bootstrap.password.pending");
        fs::remove(legacy); // Refuse to silently discard unrecognised files.
    }
    directory(state / "volume");
    const auto old_data = share / "@cloudsync";
    if (fs::is_symlink(old_data)) throw std::runtime_error("legacy database path cannot be a symlink");
    if (fs::is_directory(old_data) && !fs::is_empty(old_data)) {
        if (fs::exists(state / "volume/@cloudsync")) throw std::runtime_error("both legacy and current databases exist");
        run_required({"mv", "--", old_data.string(), (state / "volume/@cloudsync").string()}, 180);
    }
}
void install_rootfs(const fs::path& application, const fs::path& state) {
    const auto root = state / "rootfs";
    const auto staged = state / "rootfs.new";
    const auto previous = state / "rootfs.previous";
    for (const auto& path : {root, staged, previous})
        if (fs::is_symlink(path)) throw std::runtime_error("rootfs path cannot be a symlink");
    auto checksum = read_file(application / "rootfs.sha256", 256);
    if (checksum.size() < 64 || checksum.substr(64) != "  rootfs.tar.gz\n" ||
        checksum.substr(0, 64).find_first_not_of("0123456789abcdef") != std::string::npos)
        throw std::runtime_error("invalid runtime checksum manifest");
    auto actual = run({"sha256sum", (application / "rootfs.tar.gz").string()}, 120);
    if (actual.exit_code || actual.output.substr(0, 64) != checksum.substr(0, 64))
        throw std::runtime_error("runtime archive checksum mismatch");
    if (!fs::exists(root) && fs::is_directory(previous)) {
        fs::rename(previous, root);
        fs::remove(state / "runtime-version");
    }
    if (fs::is_directory(root) && fs::exists(state / "runtime-version") &&
        read_file(state / "runtime-version", 256) == checksum) return;
    fs::remove_all(staged);
    directory(staged);
    run_required({"tar", "--extract", "--gzip", "--numeric-owner", "--same-owner", "--file",
                  (application / "rootfs.tar.gz").string(), "--directory", staged.string()}, 180);
    if (fs::is_directory(root)) {
        for (const char* name : {"etc", "usr/syno/etc", "var/packages/CloudSync/etc", "var/packages/CloudSync/var",
                                 "var/packages/CloudSync/home"}) {
            if (!fs::is_directory(root / name)) continue;
            directory(staged / name);
            run_required({"cp", "-a", (root / name).string() + "/.", (staged / name).string() + "/"}, 120);
        }
        fs::remove_all(previous);
        fs::rename(root, previous);
    }
    fs::rename(staged, root);
    write_atomic(state / "runtime-version", checksum);
}
void redirect_log(const fs::path& state) {
    const auto path = state / "startup.log";
    struct stat info{};
    if (::lstat(path.c_str(), &info) == 0) {
        if (!S_ISREG(info.st_mode) || info.st_uid != 0) throw std::runtime_error("invalid startup log file");
        if (info.st_size > 8 * 1024 * 1024) fs::rename(path, state / "startup.log.previous");
    }
    int fd = ::open(path.c_str(), O_WRONLY | O_CREAT | O_APPEND | O_NOFOLLOW | O_CLOEXEC, 0600);
    if (fd < 0 || ::fchmod(fd, 0600) != 0 || ::dup2(fd, STDOUT_FILENO) < 0 || ::dup2(fd, STDERR_FILENO) < 0) {
        if (fd >= 0) ::close(fd);
        throw std::runtime_error("cannot open private startup log");
    }
    if (fd > 2) ::close(fd);
}
void verify_gateway_denies(const fs::path& path) {
    // The gateway unit/integration tests verify HTTP semantics. At startup a
    // connection probe also ensures the socket is live, without issuing a ticket.
    int fd = ::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0) throw std::runtime_error("cannot probe gateway");
    sockaddr_un address{}; address.sun_family = AF_UNIX;
    const auto value = path.string();
    if (value.size() >= sizeof(address.sun_path)) { ::close(fd); throw std::runtime_error("gateway socket path too long"); }
    std::memcpy(address.sun_path, value.c_str(), value.size() + 1);
    timeval timeout{2, 0};
    ::setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout));
    ::setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout));
    constexpr const char* probe = "GET /app/cloudsync-native/ HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    bool good = ::connect(fd, reinterpret_cast<sockaddr*>(&address), sizeof(address)) == 0 &&
                ::send(fd, probe, std::strlen(probe), MSG_NOSIGNAL) == static_cast<ssize_t>(std::strlen(probe));
    std::string response;
    while (good && response.find("\r\n") == std::string::npos && response.size() < 256) {
        char data[128]; auto n = ::recv(fd, data, sizeof(data), 0);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) { good = false; break; }
        response.append(data, static_cast<std::size_t>(n));
    }
    ::close(fd);
    if (!good || (response.rfind("HTTP/1.1 403", 0) != 0 && response.rfind("HTTP/1.0 403", 0) != 0))
        throw std::runtime_error("gateway did not reject an unauthenticated request");
}
} // namespace

int runtime_main(int argc, char** argv) {
    if (argc != 5) throw std::runtime_error("runtime requires APP SHARE STATE PACKAGE_VAR");
    if (::geteuid() != 0) throw std::runtime_error("runtime requires root inside the service namespace");
    if (fs::read_symlink("/proc/self/ns/mnt") == fs::read_symlink("/proc/1/ns/mnt"))
        throw std::runtime_error("runtime must be launched in a private mount namespace");
    const auto application = fs::canonical(argv[1]);
    const auto share = fs::canonical(argv[2]);
    const auto state = fs::canonical(argv[3]);
    const auto volume_view = fs::canonical(argv[4]) / "cloudsync-volume";
    const auto root = state / "rootfs";
    const auto gateway = application / "fnos-sso.sock";
    private_state(state);
    if (!owner_uid(state / "owner")) throw std::runtime_error("owner must be a current fnOS administrator");
    ::umask(0077);
    rlimit limit{0, 0}; ::setrlimit(RLIMIT_CORE, &limit);
    ::signal(SIGTERM, on_signal); ::signal(SIGINT, on_signal);
    migrate_legacy(share, state);
    redirect_log(state);
    fs::remove(state / "ready");
    std::set<pid_t> children;
    bool engine_started = false;
    auto cleanup = [&] {
        std::error_code ignored;
        fs::remove(state / "ready", ignored);
        if (engine_started) {
            try { dsm(root, {"/var/packages/CloudSync/target/bin/cloud-sync-starter", "--stop"}, 15); } catch (...) {}
        }
        for (auto child : children) ::kill(child, SIGTERM);
        fs::remove(gateway, ignored);
    };
    try {
        install_rootfs(application, state);
        if (::mount(nullptr, "/", nullptr, MS_REC | MS_PRIVATE, nullptr) != 0)
            throw std::runtime_error("cannot make service mounts private");
        run_required({"mount", "-t", "proc", "-o", "nosuid,nodev,noexec", "proc", (root / "proc").string()});
        run_required({"mount", "-t", "tmpfs", "-o", "nosuid,nodev,mode=0755", "tmpfs", (root / "run").string()});
        run_required({"mount", "-t", "tmpfs", "-o", "nosuid,nodev,mode=1777", "tmpfs", (root / "tmp").string()});
        run_required({"systemd-tmpfiles", "--root", root.string(), "--create", "run-synosdk.conf", "run-synosdk-lock.conf"});
        for (const char* name : {"tmp/cloudsync-package", "var/packages/CloudSync/var"}) directory(root / name);
        directory(root / "var/packages/CloudSync/home", 0700);
        directory(volume_view);
        struct stat info{};
        if (::stat(volume_view.c_str(), &info) != 0 || info.st_uid != 0 || info.st_gid != 0 || (info.st_mode & 0777) != 0755)
            throw std::runtime_error("invalid private volume view");
        for (const auto& path : {state / "volume/@cloudsync", share / "@cloudsync", volume_view / "@cloudsync"}) directory(path, 0700);
        run_required({"mount", "--bind", volume_view.string(), (root / "volume1").string()});
        run_required({"mount", "--bind", (state / "volume/@cloudsync").string(), (root / "volume1/@cloudsync").string()});
        for (const char* device : {"null", "zero", "random", "urandom"}) {
            touch(root / "dev" / device);
            run_required({"mount", "--bind", std::string("/dev/") + device, (root / "dev" / device).string()});
        }
        for (const char* name : {"run/synostorage", "run/synoplugind/tmp", "var/log", "usr/syno/etc/private",
                                 "usr/syno/etc/preference", "etc/nginx", "etc/samba", "var/lib/nginx", "var/log/nginx",
                                 "usr/syno/synoman/webman/3rdparty", "var/cache/js_config_parser"}) directory(root / name);
        directory(root / "usr/syno/etc/private/session", 01777);
        for (const char* name : {"run/ha", "run/ha/lock"}) {
            directory(root / name);
            if (::chown((root / name).c_str(), 1, 1) != 0) throw std::runtime_error("cannot initialise vendor lock owner");
        }
        auto device = run({"findmnt", "--first-only", "-n", "--nofsroot", "-o", "SOURCE", "--target", share.string()});
        while (!device.output.empty() && device.output.back() == '\n') device.output.pop_back();
        if (device.exit_code || device.output.empty() || device.output.find_first_of("\r\n\t") != std::string::npos)
            throw std::runtime_error("cannot identify application filesystem");
        write_atomic(root / "run/synostorage/volumetab", device.output + "\t/volume1\tnormal\tnot-building\tloc-internal\tcnr-internal\n", 0644);
        if (!fs::exists(root / "etc/shadow")) {
            for (const char* name : {"passwd", "group", "group_desc", "nsswitch.conf", "synouser.conf", "synoinfo.conf"})
                install_file(root / "etc.defaults" / name, root / "etc" / name);
            install_file(root / "etc.defaults/shadow", root / "etc/shadow", 0600);
            run_required({"cp", "-a", (root / "etc.defaults/pam.d").string(), (root / "etc").string() + "/"});
            // DSM stores the user data defaults as a directory in this PAT.
            run_required({"cp", "-a", (root / "usr/syno/etc.defaults/user.data.conf").string(),
                          (root / "usr/syno/etc").string() + "/"});
        }
        install_file(root / "usr/syno/etc.defaults/webapi/scope", root / "usr/syno/etc/webapi/scope");
        install_file(root / "usr/syno/etc.defaults/www/DSM.json", root / "usr/syno/etc/www/DSM.json");
        install_file(root / "etc.defaults/ssl/certs/ca-certificates.crt", root / "etc/ssl/certs/ca-certificates.crt");
        install_file(fs::canonical("/etc/resolv.conf"), root / "etc/resolv.conf");
        link_to("/var/packages/CloudSync/target/app", root / "usr/syno/synoman/webman/3rdparty/CloudSync");
        link_to("/var/packages/CloudSync/target/lib/SYNO.CloudSync.lib", root / "usr/syno/synoman/webapi/SYNO.CloudSync.lib");
        run_required({"mount", "-t", "tmpfs", "-o", "nosuid,nodev,noexec,mode=1777,size=16m", "tmpfs", (root / "usr/syno/etc/private/session").string()});
        ::umask(0022);
        dsm(root, {"/usr/syno/bin/synobootseq", "--set-rootfs-ready"});
        dsm(root, {"/usr/syno/lib/systemd/scripts/syno-local-auth-rebuild.sh"});
        dsm(root, {"/usr/syno/bin/cgi-keygen"});
        dsm(root, {"/usr/syno/sbin/synoappconfigcache"});
        dsm(root, {"/usr/syno/sbin/synoplugind"});
        wait_sockets({root / "run/synoplugind/server.sock"}, children);
        children.insert(spawn({"/usr/bin/env", "-i", native_path, "/usr/sbin/chroot", "--userspec=tokenmgr:tokenmgr", root.string(), "/usr/syno/bin/synotokenmgr"}));
        dsm(root, {"/usr/syno/sbin/synocgid", "-D"});
        children.insert(spawn(dsm_argv(root, {"/usr/syno/bin/synotaskmgr"})));
        children.insert(spawn(dsm_argv(root, {"/usr/bin/redis-server", "/usr/syno/etc.defaults/synocached/synocached.default.conf", "--supervised", "no", "--save", "", "--appendonly", "no"})));
        children.insert(spawn({"/usr/bin/env", "-i", native_path, "SOCKET=/run/synoscgi.sock", "/usr/sbin/chroot", root.string(), "/usr/syno/sbin/synoscgi", "--mode=scgi", "--idle-child=1", "--max-child=4"}));
        children.insert(spawn(dsm_argv(root, {"/usr/bin/synonode", "/usr/syno/sbin/synoscgi_socket.js", "debug"}), true));
        wait_sockets({root / "run/synoscgi.sock", root / "run/synoscgi_socket.sock", root / "run/synocached.sock", root / "run/syno_background_task.sock"}, children);
        dsm(root, {"/usr/syno/bin/synobootseq", "--set-start-services"});
        dsm(root, {"/usr/syno/lib/systemd/scripts/before-dsm-ready.sh", "start"});
        dsm(root, {"/usr/syno/bin/synobootseq", "--set-boot-done"});
        install_file(application / "nginx.conf", root / "etc/nginx/cloudsync.conf");
        install_file(application / "sso.html", root / "run/cloudsync-sso.html");
        install_file(application / "sso.js", root / "run/cloudsync-sso.js");
        children.insert(spawn(dsm_argv(root, {"/usr/bin/nginx", "-p", "/var/lib/nginx", "-c", "/etc/nginx/cloudsync.conf", "-g", "daemon off;"})));
        std::vector<std::string> config{"configure", root.string(), state.string(), share.string()};
        std::vector<char*> config_args;
        for (auto& value : config) config_args.push_back(value.data());
        if (configure_main(static_cast<int>(config_args.size()), config_args.data()) != 0)
            throw std::runtime_error("native configuration failed");
        dsm(root, {"/usr/syno/bin/synosetkeyvalue", "/var/packages/CloudSync/etc/setting.conf", "enable", "true"});
        engine_started = true;
        dsm(root, {"/var/packages/CloudSync/target/bin/cloud-sync-starter", "--start"});
        wait_sockets({root / "tmp/cloud-sync-socket"}, children);
        dsm(root, {"/var/packages/CloudSync/target/bin/cloud-sync-starter", "--status"});
        if (http_request("GET", "/healthz", "", {}, 15132, 2).status != 200)
            throw std::runtime_error("management health check failed");
        fs::remove(gateway);
        children.insert(spawn({(application / "cloudsync-native").string(), "gateway", gateway.string(), (root / "run/.cloudsync-sso-password").string(), (state / "owner").string()}));
        wait_sockets({gateway}, children);
        touch(root / "run/fnos-sso.sock");
        run_required({"mount", "--bind", gateway.string(), (root / "run/fnos-sso.sock").string()});
        verify_gateway_denies(gateway);
        write_atomic(state / "ready", "native_runtime_ready=yes\n");
        notify_ready();
        std::cout << "native_runtime_ready=yes\n" << std::flush;
        while (!stopping) {
            int status = 0;
            const auto child = ::waitpid(-1, &status, WNOHANG);
            if (child > 0) {
                if (children.erase(child)) throw std::runtime_error("a supervised runtime process exited");
            } else if (child < 0 && errno != EINTR && errno != ECHILD) throw std::runtime_error("runtime process wait failed");
            else std::this_thread::sleep_for(std::chrono::milliseconds(100));
        }
        cleanup();
        return 0;
    } catch (...) { cleanup(); throw; }
}
} // namespace cloudsync
