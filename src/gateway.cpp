#include "common.hpp"

#include <algorithm>
#include <array>
#include <atomic>
#include <cerrno>
#include <chrono>
#include <condition_variable>
#include <csignal>
#include <cstring>
#include <deque>
#include <fcntl.h>
#include <iostream>
#include <limits>
#include <map>
#include <mutex>
#include <netinet/in.h>
#include <poll.h>
#include <set>
#include <sstream>
#include <string_view>
#include <sys/socket.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <thread>
#include <unistd.h>
#include <arpa/inet.h>

namespace cloudsync {
namespace {
using Clock = std::chrono::steady_clock;
using Deadline = Clock::time_point;
constexpr std::size_t kHeaderLimit = 8192;
constexpr std::size_t kHeaderCount = 48;
constexpr std::size_t kTicketLength = 43;
constexpr std::size_t kTicketLimit = 64;
constexpr std::size_t kWorkerCount = 4;
constexpr std::size_t kConnectionLimit = 16;
constexpr unsigned short kManagementPort = 15132;
constexpr uid_t kNginxUid = 1023;
constexpr const char* kAppPath = "/app/cloudsync-native";
volatile std::sig_atomic_t interrupted = 0;

void signal_stop(int) { interrupted = 1; }

class Fd {
public:
    explicit Fd(int value = -1) : value_(value) {}
    ~Fd() { if (value_ >= 0) ::close(value_); }
    Fd(const Fd&) = delete;
    Fd& operator=(const Fd&) = delete;
    int get() const { return value_; }
    int release() { int result = value_; value_ = -1; return result; }
private:
    int value_;
};

struct HttpError : std::runtime_error {
    explicit HttpError(int status) : std::runtime_error("gateway request failed"), status(status) {}
    int status;
};

bool wait_io(int fd, short events, Deadline deadline) {
    for (;;) {
        auto remaining = std::chrono::duration_cast<std::chrono::milliseconds>(deadline - Clock::now()).count();
        if (remaining <= 0) return false;
        pollfd item{fd, events, 0};
        int result = ::poll(&item, 1, static_cast<int>(std::min<long long>(remaining + 1, 15000)));
        if (result > 0) return (item.revents & (events | POLLERR | POLLHUP)) != 0;
        if (result == 0) return false;
        if (errno != EINTR) throw HttpError(400);
    }
}

std::string trim_ows(std::string value) {
    auto first = value.find_first_not_of(" \t");
    if (first == std::string::npos) return {};
    return value.substr(first, value.find_last_not_of(" \t") - first + 1);
}

bool header_name_char(unsigned char value) {
    return (value >= 'A' && value <= 'Z') || (value >= 'a' && value <= 'z') ||
           (value >= '0' && value <= '9') || std::string_view("!#$%&'*+-.^_`|~").find(value) != std::string_view::npos;
}

struct Request {
    std::string method;
    std::string target;
    Headers headers;
    std::string body;

    std::optional<std::string> one(const std::string& name) const {
        std::optional<std::string> result;
        for (const auto& item : headers) {
            if (item.first != name) continue;
            if (result) return std::nullopt;
            result = item.second;
        }
        return result;
    }
};

Request parse_headers(const std::string& block) {
    if (block.size() > kHeaderLimit) throw HttpError(431);
    Request result;
    std::size_t first_end = block.find("\r\n");
    if (first_end == std::string::npos || first_end > 2048) throw HttpError(400);
    const auto first = block.substr(0, first_end);
    auto a = first.find(' ');
    auto b = a == std::string::npos ? a : first.find(' ', a + 1);
    if (a == std::string::npos || b == std::string::npos || first.find(' ', b + 1) != std::string::npos)
        throw HttpError(400);
    result.method = first.substr(0, a);
    result.target = first.substr(a + 1, b - a - 1);
    auto version = first.substr(b + 1);
    if ((version != "HTTP/1.1" && version != "HTTP/1.0") || result.target.empty() || result.target[0] != '/')
        throw HttpError(400);
    for (unsigned char character : first) if (character < 0x20 || character >= 0x7f) throw HttpError(400);
    std::size_t cursor = first_end + 2;
    std::set<std::string> singleton_names{
        "host", "content-length", "transfer-encoding", "origin", "user-agent",
        "x-trim-userid", "x-trim-isadmin", "x-cloudsync-client"
    };
    std::set<std::string> seen;
    while (cursor < block.size()) {
        auto end = block.find("\r\n", cursor);
        if (end == std::string::npos) throw HttpError(400);
        if (end == cursor) {
            if (end + 2 != block.size()) throw HttpError(400);
            break;
        }
        auto line = block.substr(cursor, end - cursor);
        auto separator = line.find(':');
        if (separator == 0 || separator == std::string::npos || separator > 128 || line.size() > 4096)
            throw HttpError(400);
        auto name = line.substr(0, separator);
        for (unsigned char character : name) if (!header_name_char(character)) throw HttpError(400);
        name = lower_ascii(name);
        auto value = trim_ows(line.substr(separator + 1));
        for (unsigned char character : value)
            if ((character < 0x20 && character != '\t') || character == 0x7f) throw HttpError(400);
        if (singleton_names.count(name) && !seen.insert(name).second) throw HttpError(400);
        if (name == "transfer-encoding") throw HttpError(400);
        result.headers.emplace_back(std::move(name), std::move(value));
        if (result.headers.size() > kHeaderCount) throw HttpError(431);
        cursor = end + 2;
    }
    if (!result.one("host") || result.one("host")->empty()) throw HttpError(400);
    return result;
}

Request read_request(int fd, Deadline deadline) {
    std::string bytes;
    std::size_t end = std::string::npos;
    std::array<char, 1024> chunk{};
    while ((end = bytes.find("\r\n\r\n")) == std::string::npos) {
        if (bytes.size() >= kHeaderLimit) throw HttpError(431);
        if (!wait_io(fd, POLLIN, deadline)) throw HttpError(408);
        auto count = ::recv(fd, chunk.data(), std::min(chunk.size(), kHeaderLimit - bytes.size()), 0);
        if (count == 0) throw HttpError(400);
        if (count < 0) {
            if (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) continue;
            throw HttpError(400);
        }
        bytes.append(chunk.data(), static_cast<std::size_t>(count));
    }
    auto request = parse_headers(bytes.substr(0, end + 4));
    std::size_t expected = 0;
    if (auto length = request.one("content-length")) {
        if (length->empty() || length->size() > 2) throw HttpError(400);
        for (unsigned char c : *length) {
            if (c < '0' || c > '9') throw HttpError(400);
            expected = expected * 10 + static_cast<std::size_t>(c - '0');
        }
        if (expected > kTicketLength) throw HttpError(413);
    }
    if (request.method == "GET" && expected != 0) throw HttpError(400);
    request.body = bytes.substr(end + 4);
    if (request.body.size() > expected) throw HttpError(400); // No pipelining or ambiguous trailing bytes.
    while (request.body.size() < expected) {
        if (!wait_io(fd, POLLIN, deadline)) throw HttpError(408);
        auto count = ::recv(fd, chunk.data(), expected - request.body.size(), 0);
        if (count == 0) throw HttpError(400);
        if (count < 0) {
            if (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) continue;
            throw HttpError(400);
        }
        request.body.append(chunk.data(), static_cast<std::size_t>(count));
    }
    return request;
}

bool valid_port(const std::string& port) {
    if (port.empty() || port.size() > 5) return false;
    unsigned value = 0;
    for (unsigned char c : port) {
        if (c < '0' || c > '9') return false;
        value = value * 10 + static_cast<unsigned>(c - '0');
    }
    return value <= 65535;
}

std::optional<std::string> management_origin(std::string header) {
    header = lower_ascii(header);
    if (header.empty() || header.size() > 260 || header.find_first_of("/@?#%\\ \t\r\n") != std::string::npos)
        return std::nullopt;
    std::string host;
    if (header[0] == '[') {
        auto end = header.find(']');
        if (end == std::string::npos) return std::nullopt;
        if (end + 1 < header.size() && (header[end + 1] != ':' || !valid_port(header.substr(end + 2))))
            return std::nullopt;
        in6_addr address{};
        if (::inet_pton(AF_INET6, header.substr(1, end - 1).c_str(), &address) != 1) return std::nullopt;
        std::array<char, INET6_ADDRSTRLEN> formatted{};
        if (!::inet_ntop(AF_INET6, &address, formatted.data(), formatted.size())) return std::nullopt;
        host = "[" + std::string(formatted.data()) + "]";
    } else {
        auto colon = header.find(':');
        if (colon != std::string::npos && !valid_port(header.substr(colon + 1))) return std::nullopt;
        host = header.substr(0, colon);
        if (host.empty() || host.size() > 253) return std::nullopt;
        for (unsigned char c : host)
            if (!((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '.' || c == '-')) return std::nullopt;
    }
    return "http://" + host + ":" + std::to_string(kManagementPort);
}

std::optional<std::string> canonical_ip(const std::string& value) {
    if (value.empty() || value.size() >= INET6_ADDRSTRLEN) return std::nullopt;
    std::array<char, INET6_ADDRSTRLEN> buffer{};
    in_addr v4{};
    if (::inet_pton(AF_INET, value.c_str(), &v4) == 1) {
        if (!::inet_ntop(AF_INET, &v4, buffer.data(), buffer.size())) return std::nullopt;
        return std::string(buffer.data());
    }
    in6_addr v6{};
    if (::inet_pton(AF_INET6, value.c_str(), &v6) == 1) {
        if (!::inet_ntop(AF_INET6, &v6, buffer.data(), buffer.size())) return std::nullopt;
        return std::string(buffer.data());
    }
    return std::nullopt;
}

bool trusted_gateway(uid_t peer, uid_t allowed, uid_t owner, const Request& request) {
    return peer == allowed && request.one("x-trim-userid") == std::optional<std::string>(std::to_string(owner)) &&
        request.one("x-trim-isadmin") == std::optional<std::string>("true");
}

class TicketStore {
public:
    std::optional<std::string> issue(const std::string& origin, Deadline now = Clock::now()) {
        std::lock_guard<std::mutex> lock(mutex_);
        for (auto it = tickets_.begin(); it != tickets_.end(); ) {
            if (it->second.deadline <= now) it = tickets_.erase(it);
            else ++it;
        }
        if (tickets_.size() >= kTicketLimit) return std::nullopt;
        std::string token;
        do { token = random_token(32); } while (tickets_.count(token));
        if (token.size() != kTicketLength) throw std::runtime_error("invalid random token encoding");
        tickets_.emplace(token, Ticket{now + std::chrono::seconds(30), origin});
        return token;
    }
    bool take(const std::string& token, const std::string& origin, Deadline now = Clock::now()) {
        std::lock_guard<std::mutex> lock(mutex_);
        auto it = tickets_.find(token);
        if (it == tickets_.end() || it->second.deadline <= now || it->second.origin != origin) return false;
        tickets_.erase(it);
        return true;
    }
private:
    struct Ticket { Deadline deadline; std::string origin; };
    std::map<std::string, Ticket> tickets_;
    std::mutex mutex_;
};

// A trusted, non-writable parent makes the inode check + unlink safe from untrusted replacement.
std::string private_file(const fs::path& path, uid_t expected_uid, bool consume) {
    if (!path.is_absolute() || path.filename().empty()) throw std::runtime_error("private file path must be absolute");
    auto parent = fs::canonical(path.parent_path());
    Fd directory(::open(parent.c_str(), O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW));
    struct stat parent_info{};
    if (directory.get() < 0 || ::fstat(directory.get(), &parent_info) < 0 || parent_info.st_uid != expected_uid ||
        (parent_info.st_mode & 0022)) throw std::runtime_error("unsafe private file parent");
    const auto name = path.filename().string();
    Fd descriptor(::openat(directory.get(), name.c_str(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK));
    struct stat info{};
    if (descriptor.get() < 0 || ::fstat(descriptor.get(), &info) < 0 || !S_ISREG(info.st_mode) ||
        info.st_uid != expected_uid || (info.st_mode & 0077) || info.st_nlink != 1 || info.st_size <= 0 || info.st_size > 4096)
        throw std::runtime_error("unsafe private file");
    std::string content;
    std::array<char, 4097> bytes{};
    for (;;) {
        auto count = ::read(descriptor.get(), bytes.data(), bytes.size());
        if (count < 0 && errno == EINTR) continue;
        if (count < 0) throw std::runtime_error("cannot read private file");
        if (!count) break;
        content.append(bytes.data(), static_cast<std::size_t>(count));
        if (content.size() > 4096) throw std::runtime_error("private file too large");
    }
    if (content.empty()) throw std::runtime_error("empty private file");
    if (consume) {
        struct stat current{};
        if (::fstatat(directory.get(), name.c_str(), &current, AT_SYMLINK_NOFOLLOW) < 0 ||
            current.st_dev != info.st_dev || current.st_ino != info.st_ino || !S_ISREG(current.st_mode) ||
            ::unlinkat(directory.get(), name.c_str(), 0) < 0) throw std::runtime_error("private file changed during consumption");
    }
    return content;
}

struct Policy {
    uid_t gateway_peer = 0;
    uid_t nginx_peer = kNginxUid;
    unsigned short upstream_port = kManagementPort;
    bool sandbox = false;
    std::chrono::milliseconds request_timeout{15000};
    std::chrono::milliseconds owner_check_interval{2000};

    std::optional<uid_t> current_owner(const fs::path& path) const {
#ifdef CLOUDSYNC_GATEWAY_TEST
        if (sandbox) {
            try {
                const auto text = private_file(path, ::geteuid(), false);
                if (text == std::to_string(::geteuid()) + "\n") return ::geteuid();
            } catch (const std::exception&) {}
            return std::nullopt;
        }
#endif
        return owner_uid(path);
    }
};

void respond(int fd, int status, const Headers& headers = {}) {
    std::string response = "HTTP/1.1 " + std::to_string(status) + " ";
    switch (status) {
        case 204: response += "No Content"; break;
        case 303: response += "See Other"; break;
        case 400: response += "Bad Request"; break;
        case 403: response += "Forbidden"; break;
        case 404: response += "Not Found"; break;
        case 405: response += "Method Not Allowed"; break;
        case 408: response += "Request Timeout"; break;
        case 413: response += "Content Too Large"; break;
        case 431: response += "Request Header Fields Too Large"; break;
        case 502: response += "Bad Gateway"; break;
        case 503: response += "Service Unavailable"; break;
        default: response += "Internal Server Error";
    }
    response += "\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n";
    if (status != 204) response += "Content-Length: 0\r\n";
    for (const auto& header : headers) {
        if (header.first.find_first_of("\r\n:") != std::string::npos || header.second.find_first_of("\r\n") != std::string::npos)
            throw std::runtime_error("invalid upstream response header");
        response += header.first + ": " + header.second + "\r\n";
    }
    response += "\r\n";
    const auto deadline = Clock::now() + std::chrono::seconds(2);
    std::size_t offset = 0;
    while (offset < response.size()) {
        if (!wait_io(fd, POLLOUT, deadline)) return;
        auto count = ::send(fd, response.data() + offset, response.size() - offset, MSG_NOSIGNAL);
        if (count < 0) {
            if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) continue;
            return;
        }
        if (count == 0) return;
        offset += static_cast<std::size_t>(count);
    }
}

class Gateway {
public:
    Gateway(Policy policy, fs::path owner_path, uid_t owner, std::string password)
        : policy_(policy), owner_path_(std::move(owner_path)), owner_(owner), password_(std::move(password)) {
        try {
            for (std::size_t i = 0; i < kWorkerCount; ++i) workers_.emplace_back([this] { worker(); });
        } catch (...) {
            stop();
            throw;
        }
    }
    ~Gateway() { stop(); }
    bool enqueue(int descriptor, uid_t peer) {
        std::lock_guard<std::mutex> lock(mutex_);
        if (stopping_ || jobs_.size() + active_.size() >= kConnectionLimit) return false;
        jobs_.push_back(Job{descriptor, peer, Clock::now() + policy_.request_timeout});
        ready_.notify_one();
        return true;
    }
    bool owner_valid() const { return policy_.current_owner(owner_path_) == std::optional<uid_t>(owner_); }
    void stop() {
        {
            std::lock_guard<std::mutex> lock(mutex_);
            if (stopping_) return;
            stopping_ = true;
            for (const auto& job : jobs_) ::close(job.fd);
            jobs_.clear();
            for (int descriptor : active_) ::shutdown(descriptor, SHUT_RDWR);
        }
        ready_.notify_all();
        for (auto& worker : workers_) if (worker.joinable()) worker.join();
        std::fill(password_.begin(), password_.end(), '\0');
    }
private:
    struct Job { int fd; uid_t peer; Deadline deadline; };
    Policy policy_;
    fs::path owner_path_;
    uid_t owner_;
    std::string password_;
    TicketStore tickets_;
    std::mutex mutex_;
    std::condition_variable ready_;
    std::deque<Job> jobs_;
    std::set<int> active_;
    bool stopping_ = false;
    std::vector<std::thread> workers_;

    Headers native_login(const std::string& origin, const std::string& ip, const Request& request) {
        const auto body = form_encode({{"api", "SYNO.API.Auth"}, {"method", "login"}, {"version", "6"},
            {"account", "cloudsync-admin"}, {"passwd", password_}, {"session", "DSM"},
            {"format", "cookie"}, {"enable_syno_token", "yes"}});
        auto response = http_request("POST", "/webapi/entry.cgi", body,
            {{"Host", origin.substr(7)}, {"Content-Type", "application/x-www-form-urlencoded"},
             {"X-CloudSync-Client", ip}, {"User-Agent", request.one("user-agent").value_or("")}}, policy_.upstream_port, 12);
        if (response.status != 200 || response.body.size() > 65536 || !parse_json(response.body)["success"].bool_value())
            throw HttpError(502);
        Headers cookies;
        bool session_cookie = false;
        std::size_t total = 0;
        for (const auto& value : response.all("set-cookie")) {
            if (value.size() > 8192 || value.find_first_of("\r\n") != std::string::npos || cookies.size() >= 16)
                throw HttpError(502);
            total += value.size();
            if (total > 16384) throw HttpError(502);
            if (value.rfind("id=", 0) == 0 && value.size() > 3 && value[3] != ';') session_cookie = true;
            cookies.emplace_back("Set-Cookie", value);
        }
        if (!session_cookie) throw HttpError(502);
        return cookies;
    }
    void handle(const Job& job) {
        const auto request = read_request(job.fd, job.deadline);
        if (!owner_valid()) throw HttpError(403);
        if (request.method == "GET") {
            const auto path = request.target.substr(0, request.target.find('?'));
            if (path != kAppPath && path != std::string(kAppPath) + "/" && path != "/") throw HttpError(404);
            if (!trusted_gateway(job.peer, policy_.gateway_peer, owner_, request)) throw HttpError(403);
            auto origin = management_origin(request.one("host").value_or(""));
            if (!origin) throw HttpError(400);
            auto token = tickets_.issue(*origin);
            if (!token) throw HttpError(503);
            respond(job.fd, 303, {{"Location", *origin + "/fnos-sso#" + *token}});
            return;
        }
        if (request.method != "POST") {
            respond(job.fd, 405, {{"Allow", "GET, POST"}});
            return;
        }
        if (request.target != "/fnos-sso/consume" || job.peer != policy_.nginx_peer) throw HttpError(403);
        if (request.one("content-length") != std::optional<std::string>(std::to_string(kTicketLength)) ||
            request.body.size() != kTicketLength) throw HttpError(400);
        for (unsigned char c : request.body) {
            if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '-' || c == '_'))
                throw HttpError(400);
        }
        auto ip = canonical_ip(request.one("x-cloudsync-client").value_or(""));
        if (!ip) throw HttpError(400);
        auto origin = request.one("origin").value_or("");
        if (!tickets_.take(request.body, origin)) throw HttpError(403);
        Headers cookies;
        try { cookies = native_login(origin, *ip, request); }
        catch (const std::exception&) { throw HttpError(502); }
        if (!owner_valid()) throw HttpError(403);
        respond(job.fd, 204, cookies);
    }
    void worker() {
        for (;;) {
            Job job{};
            {
                std::unique_lock<std::mutex> lock(mutex_);
                ready_.wait(lock, [this] { return stopping_ || !jobs_.empty(); });
                if (stopping_) return;
                job = jobs_.front();
                jobs_.pop_front();
                active_.insert(job.fd);
            }
            {
                Fd descriptor(job.fd);
                try { handle(job); }
                catch (const HttpError& error) { try { respond(job.fd, error.status); } catch (...) {} }
                catch (const std::exception&) { try { respond(job.fd, 500); } catch (...) {} }
                // Keep the descriptor alive while removing it from active_: stop() must never target a recycled fd.
                std::lock_guard<std::mutex> lock(mutex_);
                active_.erase(job.fd);
            }
        }
    }
};

class SocketFile {
public:
    explicit SocketFile(fs::path path) : path_(std::move(path)) {}
    void remember() {
        if (::lstat(path_.c_str(), &info_) < 0 || !S_ISSOCK(info_.st_mode)) throw std::runtime_error("gateway socket was replaced");
        remembered_ = true;
    }
    void remove() noexcept {
        if (!remembered_) return;
        struct stat current{};
        if (::lstat(path_.c_str(), &current) == 0 && S_ISSOCK(current.st_mode) &&
            current.st_dev == info_.st_dev && current.st_ino == info_.st_ino) ::unlink(path_.c_str());
        remembered_ = false;
    }
    ~SocketFile() { remove(); }
private:
    fs::path path_;
    struct stat info_{};
    bool remembered_ = false;
};

} // namespace

int gateway_main(int argc, char** argv) {
    Policy policy;
#ifdef CLOUDSYNC_GATEWAY_TEST
    if (argc == 6 && std::string(argv[4]) == "--test-sandbox") {
        if (::geteuid() == 0 || !valid_port(argv[5]) || std::string(argv[5]) == "0")
            throw std::runtime_error("test sandbox requires a non-root user and loopback test port");
        policy.sandbox = true;
        policy.gateway_peer = ::geteuid();
        policy.nginx_peer = ::geteuid();
        policy.upstream_port = static_cast<unsigned short>(std::stoul(argv[5]));
        policy.request_timeout = std::chrono::milliseconds(800);
        policy.owner_check_interval = std::chrono::milliseconds(200);
    } else
#endif
    if (argc != 4) throw std::runtime_error("usage: cloudsync-native gateway SOCKET PASSWORD OWNER");
    if (!policy.sandbox && ::geteuid() != 0) throw std::runtime_error("gateway requires root");
    const fs::path socket_path(argv[1]), password_path(argv[2]), owner_path(argv[3]);
    if (!socket_path.is_absolute() || socket_path.string().size() >= sizeof(sockaddr_un::sun_path))
        throw std::runtime_error("invalid gateway socket path");
    auto owner = policy.current_owner(owner_path);
    if (!owner) throw std::runtime_error("gateway owner must be a current fnOS administrator");
    const auto parent = fs::canonical(socket_path.parent_path());
    struct stat directory_info{};
    if (::stat(parent.c_str(), &directory_info) < 0 || !S_ISDIR(directory_info.st_mode) ||
        directory_info.st_uid != (policy.sandbox ? ::geteuid() : 0) || (directory_info.st_mode & 0022))
        throw std::runtime_error("unsafe gateway socket directory");
    // Keep the lock file in place: deleting it could let another process lock a different inode.
    Fd instance_lock(::open((socket_path.string() + ".lock").c_str(), O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600));
    struct stat lock_info{};
    if (instance_lock.get() < 0 || ::fstat(instance_lock.get(), &lock_info) < 0 || !S_ISREG(lock_info.st_mode) ||
        lock_info.st_uid != (policy.sandbox ? ::geteuid() : 0) || (lock_info.st_mode & 0077) || lock_info.st_nlink != 1 ||
        ::flock(instance_lock.get(), LOCK_EX | LOCK_NB) != 0) throw std::runtime_error("gateway is already running or has an unsafe lock");
    auto password = private_file(password_path, policy.sandbox ? ::geteuid() : 0, true);
    if (password.find('\0') != std::string::npos || password.find_first_of("\r\n") != std::string::npos)
        throw std::runtime_error("invalid private password file");
    struct stat previous{};
    if (::lstat(socket_path.c_str(), &previous) == 0) {
        if (!S_ISSOCK(previous.st_mode) || previous.st_uid != (policy.sandbox ? ::geteuid() : 0))
            throw std::runtime_error("refusing to replace gateway path");
        if (::unlink(socket_path.c_str()) < 0) throw std::runtime_error("cannot remove old gateway socket");
    } else if (errno != ENOENT) throw std::runtime_error("cannot inspect gateway socket path");
    Fd listener(::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0));
    if (listener.get() < 0) throw std::runtime_error("cannot create gateway socket");
    sockaddr_un address{};
    address.sun_family = AF_UNIX;
    std::memcpy(address.sun_path, socket_path.c_str(), socket_path.string().size() + 1);
    mode_t old_mask = ::umask(0077);
    int bound = ::bind(listener.get(), reinterpret_cast<sockaddr*>(&address), sizeof(address));
    ::umask(old_mask);
    if (bound != 0) throw std::runtime_error("cannot bind gateway socket");
    SocketFile socket_file(socket_path);
    socket_file.remember();
    if ((!policy.sandbox && ::chown(socket_path.c_str(), 0, kNginxUid) != 0) || ::chmod(socket_path.c_str(), 0660) != 0)
        throw std::runtime_error("cannot secure gateway socket");
    if (::listen(listener.get(), 32) != 0) throw std::runtime_error("cannot listen on gateway socket");
    interrupted = 0;
    struct sigaction action{};
    action.sa_handler = signal_stop;
    ::sigemptyset(&action.sa_mask);
    struct sigaction previous_term{}, previous_int{};
    if (::sigaction(SIGTERM, &action, &previous_term) < 0 || ::sigaction(SIGINT, &action, &previous_int) < 0)
        throw std::runtime_error("cannot install gateway signal handlers");
    Gateway gateway(policy, owner_path, *owner, std::move(password));
    auto next_owner_check = Clock::now();
    while (!interrupted) {
        if (Clock::now() >= next_owner_check) {
            next_owner_check = Clock::now() + policy.owner_check_interval;
            if (!gateway.owner_valid()) {
                std::cerr << "Cloud Sync gateway owner authorization was revoked.\n";
                socket_file.remove();
                // The service supervisor must observe revocation immediately, even during a blocked vendor login.
                // Process exit closes all worker sockets; systemd KillMode=control-group stops the remaining runtime.
                ::_exit(1);
            }
        }
        pollfd event{listener.get(), POLLIN, 0};
        int ready = ::poll(&event, 1, 100);
        if (ready < 0 && errno == EINTR) continue;
        if (ready < 0) throw std::runtime_error("gateway listener polling failed");
        if (ready == 0 || !(event.revents & POLLIN)) continue;
        // A bounded accept batch keeps owner revocation and shutdown responsive under connection floods.
        for (std::size_t accepted = 0; accepted < 32; ++accepted) {
            Fd connection(::accept4(listener.get(), nullptr, nullptr, SOCK_CLOEXEC | SOCK_NONBLOCK));
            if (connection.get() < 0) {
                if (errno == EAGAIN || errno == EWOULDBLOCK) break;
                if (errno == EINTR) continue;
                throw std::runtime_error("gateway accept failed");
            }
            ucred credentials{};
            socklen_t credential_size = sizeof(credentials);
            if (::getsockopt(connection.get(), SOL_SOCKET, SO_PEERCRED, &credentials, &credential_size) != 0 ||
                credential_size != sizeof(credentials)) continue;
            if (!gateway.enqueue(connection.get(), credentials.uid)) {
                static constexpr char busy[] = "HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\nCache-Control: no-store\r\n\r\n";
                (void)::send(connection.get(), busy, sizeof(busy) - 1, MSG_NOSIGNAL);
            } else connection.release();
        }
    }
    gateway.stop();
    ::sigaction(SIGTERM, &previous_term, nullptr);
    ::sigaction(SIGINT, &previous_int, nullptr);
    return 0;
}
} // namespace cloudsync
