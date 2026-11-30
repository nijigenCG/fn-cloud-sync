#include "common.hpp"

#include <algorithm>
#include <array>
#include <cerrno>
#include <charconv>
#include <climits>
#include <cstring>
#include <fcntl.h>
#include <grp.h>
#include <poll.h>
#include <pwd.h>
#include <signal.h>
#include <sys/random.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <netinet/in.h>
#include <unistd.h>

namespace cloudsync {
namespace {
using Clock = std::chrono::steady_clock;
struct FD {
    int fd = -1;
    explicit FD(int value) : fd(value) {}
    ~FD() { if (fd >= 0) ::close(fd); }
    FD(const FD&) = delete;
    FD& operator=(const FD&) = delete;
};
[[noreturn]] void fail(const char* message) { throw std::runtime_error(message); }
void write_all(int fd, const std::string& data) {
    std::size_t offset = 0;
    while (offset < data.size()) {
        auto n = ::write(fd, data.data() + offset, data.size() - offset);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) fail("file write failed");
        offset += static_cast<std::size_t>(n);
    }
}
void wait_io(int fd, short events, Clock::time_point deadline) {
    for (;;) {
        auto left = std::chrono::duration_cast<std::chrono::milliseconds>(deadline - Clock::now()).count();
        if (left <= 0) fail("I/O deadline exceeded");
        pollfd p{fd, events, 0};
        int result = ::poll(&p, 1, static_cast<int>(std::min<long long>(left, INT_MAX)));
        if (result < 0 && errno == EINTR) continue;
        if (result <= 0 || (p.revents & POLLNVAL)) fail("I/O failed or timed out");
        return;
    }
}
void send_all(int fd, const std::string& data, Clock::time_point deadline) {
    std::size_t offset = 0;
    while (offset < data.size()) {
        wait_io(fd, POLLOUT, deadline);
        auto n = ::send(fd, data.data() + offset, data.size() - offset, MSG_NOSIGNAL);
        if (n < 0 && (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK)) continue;
        if (n <= 0) fail("HTTP send failed");
        offset += static_cast<std::size_t>(n);
    }
}
std::string trim(std::string value) {
    auto begin = value.find_first_not_of(" \t\r\n");
    if (begin == std::string::npos) return {};
    auto end = value.find_last_not_of(" \t\r\n");
    return value.substr(begin, end - begin + 1);
}
std::size_t number(const std::string& value, int base = 10) {
    std::size_t result = 0;
    const auto parsed = std::from_chars(value.data(), value.data() + value.size(), result, base);
    if (value.empty() || parsed.ec != std::errc{} || parsed.ptr != value.data() + value.size())
        fail("invalid HTTP length");
    return result;
}
bool header_name(const std::string& name) {
    return !name.empty() && std::all_of(name.begin(), name.end(), [](unsigned char c) {
        return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
               (c >= '0' && c <= '9') || c == '-' || c == '_';
    });
}
class Reader {
    int fd_;
    Clock::time_point deadline_;
    std::string pending_;
    std::size_t total_ = 0;
public:
    Reader(int fd, Clock::time_point deadline) : fd_(fd), deadline_(deadline) {}
    bool more() {
        char buffer[8192];
        for (;;) {
            wait_io(fd_, POLLIN, deadline_);
            auto n = ::recv(fd_, buffer, sizeof(buffer), 0);
            if (n < 0 && (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK)) continue;
            if (n < 0) fail("HTTP receive failed");
            if (n == 0) return false;
            total_ += static_cast<std::size_t>(n);
            if (total_ > 2 * 1024 * 1024) fail("HTTP response exceeds limit");
            pending_.append(buffer, static_cast<std::size_t>(n));
            return true;
        }
    }
    std::string line() {
        for (;;) {
            auto pos = pending_.find("\r\n");
            if (pos != std::string::npos) {
                if (pos > 8192) fail("HTTP line exceeds limit");
                auto result = pending_.substr(0, pos);
                pending_.erase(0, pos + 2);
                return result;
            }
            if (pending_.size() > 8192 || !more()) fail("incomplete HTTP headers");
        }
    }
    std::string take(std::size_t count) {
        if (count > 1024 * 1024) fail("HTTP body exceeds limit");
        while (pending_.size() < count) if (!more()) fail("incomplete HTTP body");
        auto result = pending_.substr(0, count);
        pending_.erase(0, count);
        return result;
    }
    std::string rest() {
        while (more()) { if (pending_.size() > 1024 * 1024) fail("HTTP body exceeds limit"); }
        if (pending_.size() > 1024 * 1024) fail("HTTP body exceeds limit");
        return pending_;
    }
};
} // namespace

std::string read_file(const fs::path& path, std::size_t limit) {
    FD file(::open(path.c_str(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK));
    if (file.fd < 0) fail("cannot open required file");
    struct stat info{};
    if (::fstat(file.fd, &info) != 0 || !S_ISREG(info.st_mode) || info.st_size < 0 ||
        static_cast<unsigned long long>(info.st_size) > limit) fail("invalid file or file too large");
    std::string result;
    char buffer[8192];
    for (;;) {
        auto count = ::read(file.fd, buffer, sizeof(buffer));
        if (count < 0 && errno == EINTR) continue;
        if (count < 0) fail("cannot read required file");
        if (!count) return result;
        result.append(buffer, static_cast<std::size_t>(count));
        if (result.size() > limit) fail("file exceeds limit");
    }
}

void write_atomic(const fs::path& path, const std::string& data, mode_t mode) {
    fs::path temp = path;
    temp += ".pending-" + random_token(12);
    try {
        FD file(::open(temp.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, mode));
        if (file.fd < 0 || ::fchmod(file.fd, mode) != 0) fail("cannot create private state file");
        write_all(file.fd, data);
        if (::fsync(file.fd) != 0 || ::rename(temp.c_str(), path.c_str()) != 0)
            fail("cannot commit state file");
        FD directory(::open(path.parent_path().c_str(), O_RDONLY | O_DIRECTORY | O_CLOEXEC));
        if (directory.fd < 0 || ::fsync(directory.fd) != 0) fail("cannot sync state directory");
    } catch (...) { ::unlink(temp.c_str()); throw; }
}

std::string random_token(std::size_t bytes) {
    if (bytes == 0 || bytes > 1024) fail("invalid random token size");
    std::vector<unsigned char> input(bytes);
    std::size_t offset = 0;
    while (offset < bytes) {
        auto count = ::getrandom(input.data() + offset, bytes - offset, 0);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0) fail("operating system random source unavailable");
        offset += static_cast<std::size_t>(count);
    }
    const char* alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    std::string result;
    unsigned int bits = 0, accumulator = 0;
    for (auto byte : input) {
        accumulator = (accumulator << 8) | byte;
        bits += 8;
        while (bits >= 6) { bits -= 6; result.push_back(alphabet[(accumulator >> bits) & 63]); }
    }
    if (bits) result.push_back(alphabet[(accumulator << (6 - bits)) & 63]);
    return result;
}

std::optional<uid_t> owner_uid(const fs::path& path) {
    FD file(::open(path.c_str(), O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK));
    struct stat info{};
    if (file.fd < 0 || ::fstat(file.fd, &info) != 0 || !S_ISREG(info.st_mode) ||
        info.st_uid != 0 || (info.st_mode & 0077) || info.st_size <= 0 || info.st_size > 1024)
        return std::nullopt;
    std::string name;
    char buffer[1025];
    for (;;) {
        auto count = ::read(file.fd, buffer, sizeof(buffer));
        if (count < 0 && errno == EINTR) continue;
        if (count < 0) return std::nullopt;
        if (!count) break;
        name.append(buffer, static_cast<std::size_t>(count));
        if (name.size() > 1024) return std::nullopt;
    }
    name = trim(name);
    if (name.empty() || name.find_first_of("\r\n:\0", 0, 4) != std::string::npos) return std::nullopt;
    std::array<char, 65536> user_buffer{}, group_buffer{};
    passwd user{}, *user_result = nullptr;
    group admin{}, *group_result = nullptr;
    if (::getpwnam_r(name.c_str(), &user, user_buffer.data(), user_buffer.size(), &user_result) != 0 || !user_result ||
        ::getgrnam_r("Administrators", &admin, group_buffer.data(), group_buffer.size(), &group_result) != 0 || !group_result)
        return std::nullopt;
    int count = 16;
    std::vector<gid_t> groups(static_cast<std::size_t>(count));
    if (::getgrouplist(name.c_str(), user.pw_gid, groups.data(), &count) < 0) {
        if (count <= 0 || count > 65536) return std::nullopt;
        groups.resize(static_cast<std::size_t>(count));
        if (::getgrouplist(name.c_str(), user.pw_gid, groups.data(), &count) < 0) return std::nullopt;
    }
    groups.resize(static_cast<std::size_t>(count));
    if (std::find(groups.begin(), groups.end(), admin.gr_gid) == groups.end()) return std::nullopt;
    return user.pw_uid;
}

Json parse_json(const std::string& data) {
    std::string error;
    auto result = Json::parse(data, error);
    if (!error.empty()) fail("invalid JSON response or state file");
    return result;
}

std::string lower_ascii(std::string value) {
    for (char& c : value) if (c >= 'A' && c <= 'Z') c = static_cast<char>(c - 'A' + 'a');
    return value;
}

std::string url_encode(const std::string& value) {
    const char* hex = "0123456789ABCDEF";
    std::string result;
    for (unsigned char c : value) {
        if ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') ||
            c == '-' || c == '.' || c == '_' || c == '~') result.push_back(static_cast<char>(c));
        else { result.push_back('%'); result.push_back(hex[c >> 4]); result.push_back(hex[c & 15]); }
    }
    return result;
}

std::string form_encode(const Headers& fields) {
    std::string result;
    for (const auto& field : fields) {
        if (!result.empty()) result += '&';
        result += url_encode(field.first) + '=' + url_encode(field.second);
    }
    return result;
}

ProcessResult run(const std::vector<std::string>& argv, int timeout_seconds) {
    if (argv.empty() || timeout_seconds < 1) fail("invalid process invocation");
    for (const auto& arg : argv) if (arg.find('\0') != std::string::npos) fail("invalid process argument");
    int ends[2];
    if (::pipe2(ends, O_CLOEXEC) != 0) fail("cannot create process pipe");
    FD reader(ends[0]), writer(ends[1]);
    std::vector<char*> arguments;
    for (const auto& arg : argv) arguments.push_back(const_cast<char*>(arg.c_str()));
    arguments.push_back(nullptr);
    pid_t child = ::fork();
    if (child < 0) fail("cannot create child process");
    if (child == 0) {
        ::setpgid(0, 0);
        int null = ::open("/dev/null", O_RDWR);
        if (null < 0 || ::dup2(null, STDIN_FILENO) < 0 || ::dup2(null, STDERR_FILENO) < 0 ||
            ::dup2(writer.fd, STDOUT_FILENO) < 0) _exit(126);
        ::close(reader.fd); ::close(writer.fd);
        if (null > 2) ::close(null);
        ::execvp(arguments[0], arguments.data());
        _exit(127);
    }
    ::setpgid(child, child);
    ::close(writer.fd); writer.fd = -1;
    ::fcntl(reader.fd, F_SETFL, ::fcntl(reader.fd, F_GETFL) | O_NONBLOCK);
    auto deadline = Clock::now() + std::chrono::seconds(timeout_seconds);
    std::string output;
    bool eof = false, reaped = false;
    int status = 0;
    try {
        while (!eof || !reaped) {
            char bytes[8192];
            for (;;) {
                auto count = ::read(reader.fd, bytes, sizeof(bytes));
                if (count > 0) {
                    output.append(bytes, static_cast<std::size_t>(count));
                    if (output.size() > 16 * 1024 * 1024) fail("process output exceeds limit");
                } else if (count == 0) { eof = true; break; }
                else if (errno == EINTR) continue;
                else if (errno == EAGAIN || errno == EWOULDBLOCK) break;
                else fail("process pipe read failed");
            }
            if (!reaped) {
                auto result = ::waitpid(child, &status, WNOHANG);
                if (result == child) reaped = true;
                else if (result < 0 && errno != EINTR) fail("child process wait failed");
            }
            if (eof && reaped) break;
            if (Clock::now() >= deadline) fail("child process deadline exceeded");
            pollfd p{reader.fd, POLLIN, 0};
            ::poll(eof ? nullptr : &p, eof ? 0 : 1, 50);
        }
    } catch (...) {
        ::kill(-child, SIGKILL);
        if (!reaped) { ::kill(child, SIGKILL); while (::waitpid(child, &status, 0) < 0 && errno == EINTR) {} }
        throw;
    }
    return {WIFEXITED(status) ? WEXITSTATUS(status) : 128 + (WIFSIGNALED(status) ? WTERMSIG(status) : 0), output};
}

void run_required(const std::vector<std::string>& argv, int timeout_seconds) {
    const auto result = run(argv, timeout_seconds);
    if (result.exit_code) throw std::runtime_error(fs::path(argv.front()).filename().string() +
                                                 " failed (exit " + std::to_string(result.exit_code) + ")");
}

std::vector<std::string> HttpResponse::all(const std::string& name) const {
    std::vector<std::string> result;
    for (const auto& item : headers) if (lower_ascii(item.first) == lower_ascii(name)) result.push_back(item.second);
    return result;
}

HttpResponse http_request(const std::string& method, const std::string& path, const std::string& body,
                          const Headers& headers, unsigned short port, int timeout_seconds) {
    if ((method != "GET" && method != "POST") || path.empty() || path.front() != '/' ||
        path.find_first_of("\r\n ") != std::string::npos || path.find('\0') != std::string::npos ||
        body.size() > 1024 * 1024 || timeout_seconds < 1 || port == 0) fail("invalid HTTP request");
    std::string request = method + " " + path + " HTTP/1.1\r\nConnection: close\r\nContent-Length: " +
                          std::to_string(body.size()) + "\r\n";
    bool host = false;
    for (const auto& h : headers) {
        const auto name = lower_ascii(h.first);
        if (!header_name(h.first) || h.second.find_first_of("\r\n") != std::string::npos ||
            h.second.find('\0') != std::string::npos || name == "content-length" || name == "transfer-encoding" ||
            name == "connection" || (name == "host" && host)) fail("invalid HTTP request header");
        if (name == "host") host = true;
        request += h.first + ": " + h.second + "\r\n";
    }
    if (!host) request += "Host: 127.0.0.1:" + std::to_string(port) + "\r\n";
    if (request.size() > 65536) fail("HTTP request headers exceed limit");
    request += "\r\n" + body;
    FD socket(::socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0));
    if (socket.fd < 0) fail("cannot create HTTP socket");
    sockaddr_in address{};
    address.sin_family = AF_INET;
    address.sin_port = htons(port);
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    auto deadline = Clock::now() + std::chrono::seconds(timeout_seconds);
    if (::connect(socket.fd, reinterpret_cast<sockaddr*>(&address), sizeof(address)) != 0) {
        if (errno != EINPROGRESS) fail("management listener unavailable");
        wait_io(socket.fd, POLLOUT, deadline);
        int error = 0; socklen_t size = sizeof(error);
        if (::getsockopt(socket.fd, SOL_SOCKET, SO_ERROR, &error, &size) != 0 || error)
            fail("management listener unavailable");
    }
    send_all(socket.fd, request, deadline);
    Reader reader(socket.fd, deadline);
    auto status = reader.line();
    if (status.size() < 12 || (status.compare(0, 9, "HTTP/1.1 ") != 0 && status.compare(0, 9, "HTTP/1.0 ") != 0) ||
        (status.size() > 12 && status[12] != ' ')) fail("invalid HTTP status line");
    HttpResponse response;
    response.status = static_cast<int>(number(status.substr(9, 3)));
    if (response.status < 100 || response.status > 599) fail("invalid HTTP status code");
    std::size_t header_bytes = 0;
    for (;;) {
        auto line = reader.line();
        if (line.empty()) break;
        header_bytes += line.size();
        auto colon = line.find(':');
        if (colon == std::string::npos || !header_name(line.substr(0, colon)) ||
            header_bytes > 65536 || response.headers.size() >= 128 || line.find('\0') != std::string::npos)
            fail("invalid HTTP response headers");
        for (unsigned char c : line.substr(colon + 1))
            if ((c < 0x20 && c != '\t') || c == 0x7f) fail("invalid HTTP response header value");
        response.headers.emplace_back(line.substr(0, colon), trim(line.substr(colon + 1)));
    }
    auto lengths = response.all("Content-Length");
    auto encodings = response.all("Transfer-Encoding");
    if (lengths.size() > 1 || encodings.size() > 1 || (!lengths.empty() && !encodings.empty()))
        fail("ambiguous HTTP response framing");
    if (response.status == 204 || response.status == 304) return response;
    if (!encodings.empty()) {
        if (lower_ascii(encodings[0]) != "chunked") fail("unsupported HTTP response framing");
        for (;;) {
            auto line = reader.line();
            auto amount = number(line.substr(0, line.find(';')), 16);
            if (amount == 0) {
                for (unsigned i = 0; ; ++i) {
                    if (i > 128) fail("too many HTTP trailers");
                    if (reader.line().empty()) break;
                }
                break;
            }
            if (amount > 1024 * 1024 - response.body.size()) fail("HTTP body exceeds limit");
            response.body += reader.take(amount);
            if (reader.take(2) != "\r\n") fail("invalid HTTP chunk delimiter");
        }
    } else if (!lengths.empty()) response.body = reader.take(number(lengths[0]));
    else response.body = reader.rest();
    return response;
}
} // namespace cloudsync
