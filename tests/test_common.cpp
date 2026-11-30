#include "common.hpp"

#include <arpa/inet.h>
#include <atomic>
#include <chrono>
#include <cstring>
#include <fcntl.h>
#include <functional>
#include <iostream>
#include <poll.h>
#include <set>
#include <signal.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <thread>
#include <unistd.h>

using namespace cloudsync;
using Clock = std::chrono::steady_clock;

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
struct TemporaryDirectory {
    fs::path path;
    TemporaryDirectory() {
        char name[] = "/tmp/cloudsync-common-test-XXXXXX";
        const auto* made = ::mkdtemp(name);
        if (!made) throw std::runtime_error("mkdtemp failed");
        path = made;
    }
    ~TemporaryDirectory() { std::error_code ignored; fs::remove_all(path, ignored); }
};

// A tiny deterministic peer exercises the real HTTP client's wire parser. It
// never binds a public interface and each socket has a bounded wait.
class HttpPeer {
    int listener_ = -1;
    std::thread thread_;
    std::string captured_;
    std::exception_ptr error_;
public:
    unsigned short port = 0;
    explicit HttpPeer(std::string response, int delay_ms = 0, std::size_t fragment = 0) {
        listener_ = ::socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
        if (listener_ < 0) throw std::runtime_error("test socket failed");
        sockaddr_in address{};
        address.sin_family = AF_INET;
        address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        if (::bind(listener_, reinterpret_cast<sockaddr*>(&address), sizeof(address)) != 0 ||
            ::listen(listener_, 1) != 0) {
            ::close(listener_);
            throw std::runtime_error("test listener failed");
        }
        socklen_t length = sizeof(address);
        if (::getsockname(listener_, reinterpret_cast<sockaddr*>(&address), &length) != 0) {
            ::close(listener_);
            throw std::runtime_error("test socket name failed");
        }
        port = ntohs(address.sin_port);
        thread_ = std::thread([this, response = std::move(response), delay_ms, fragment] {
            int client = -1;
            try {
                pollfd pending{listener_, POLLIN, 0};
                if (::poll(&pending, 1, 5000) <= 0) throw std::runtime_error("test accept timeout");
                client = ::accept4(listener_, nullptr, nullptr, SOCK_CLOEXEC);
                if (client < 0) throw std::runtime_error("test accept failed");
                timeval timeout{2, 0};
                ::setsockopt(client, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout));
                ::setsockopt(client, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout));
                char data[4096];
                while (captured_.find("\r\n\r\n") == std::string::npos && captured_.size() < 65536) {
                    auto count = ::recv(client, data, sizeof(data), 0);
                    if (count <= 0) throw std::runtime_error("test request was incomplete");
                    captured_.append(data, static_cast<std::size_t>(count));
                }
                if (delay_ms) std::this_thread::sleep_for(std::chrono::milliseconds(delay_ms));
                std::size_t offset = 0;
                while (offset < response.size()) {
                    const auto amount = fragment ? std::min(fragment, response.size() - offset) : response.size() - offset;
                    const auto sent = ::send(client, response.data() + offset, amount, MSG_NOSIGNAL);
                    if (sent <= 0) break; // Expected when the client rejects malformed responses.
                    offset += static_cast<std::size_t>(sent);
                }
            } catch (...) { error_ = std::current_exception(); }
            if (client >= 0) ::close(client);
        });
    }
    HttpPeer(const HttpPeer&) = delete;
    ~HttpPeer() {
        if (thread_.joinable()) thread_.join();
        if (listener_ >= 0) ::close(listener_);
    }
    std::string finish() {
        if (thread_.joinable()) thread_.join();
        if (error_) std::rethrow_exception(error_);
        return captured_;
    }
};

HttpResponse receive(const std::string& wire, std::size_t fragment = 0) {
    HttpPeer peer(wire, 0, fragment);
    auto response = http_request("GET", "/fixture", "", {}, peer.port, 2);
    peer.finish();
    return response;
}
void rejects_http(const std::string& wire, const char* description) {
    rejects([&] { receive(wire); }, description);
}

int helper(int argc, char** argv) {
    const std::string mode = argv[2];
    if (mode == "sleep") {
        std::this_thread::sleep_for(std::chrono::seconds(5));
        return 0;
    }
    if (mode == "stderr") {
        std::cerr << "private-value-must-not-be-captured\n";
        std::cout << "public-output\n";
        return 7;
    }
    if (mode == "read-fifo" && argc == 4) {
        try { (void)read_file(argv[3]); }
        catch (const std::exception&) { return 0; }
        return 1;
    }
    if (mode == "flood") {
        const std::string bytes(8192, 'x');
        for (int i = 0; i < 4096; ++i) std::cout << bytes;
        return 0;
    }
    return 2;
}
} // namespace

int main(int argc, char** argv) {
    ::signal(SIGPIPE, SIG_IGN);
    if (argc >= 3 && std::string(argv[1]) == "--helper") return helper(argc, argv);
    try {
        TemporaryDirectory temp;
        const auto executable = fs::canonical(argv[0]).string();

        const auto state = temp.path / "state.json";
        write_atomic(state, "old");
        write_atomic(state, "new");
        check(read_file(state) == "new", "Atomic replacement preserves the committed state");
        struct stat mode{};
        check(::stat(state.c_str(), &mode) == 0 && (mode.st_mode & 0777) == 0600,
              "Private state files are 0600 independent of process umask");
        const auto external = temp.path / "external";
        const auto link = temp.path / "state-link";
        write_atomic(external, "keep");
        fs::create_symlink(external, link);
        rejects([&] { read_file(link); }, "State reads must reject symlinks");
        write_atomic(link, "replacement");
        check(!fs::is_symlink(link) && read_file(external) == "keep" && read_file(link) == "replacement",
              "Atomic writes replace symlinks without overwriting their targets");
        rejects([&] { read_file(external, 3); }, "File limits reject oversized inputs");
        rejects([&] { read_file(temp.path); }, "Directories are not accepted as state files");
        const auto fifo = temp.path / "pipe";
        if (::mkfifo(fifo.c_str(), 0600) != 0) throw std::runtime_error("mkfifo failed");
        const auto fifo_start = Clock::now();
        const auto fifo_result = run({executable, "--helper", "read-fifo", fifo.string()}, 1);
        check(fifo_result.exit_code == 0 && Clock::now() - fifo_start < std::chrono::milliseconds(500),
              "Unexpected FIFO inputs must fail before blocking open");

        std::set<std::string> tokens;
        for (int i = 0; i < 256; ++i) {
            const auto value = random_token();
            if (value.size() != 43 || value.find_first_not_of("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_") != std::string::npos)
                throw std::runtime_error("Invalid URL-safe 32-byte token representation");
            tokens.insert(value);
        }
        check(tokens.size() == 256, "Random ticket samples do not collide and use the expected alphabet");
        rejects([&] { random_token(0); }, "Zero-entropy tokens are rejected");
        rejects([&] { random_token(1025); }, "Token allocation is bounded");
        check(url_encode("a &+=/?中") == "a%20%26%2B%3D%2F%3F%E4%B8%AD", "Form values are bytewise percent encoded");
        check(form_encode({{"a&", "x=y"}, {"b", ""}}) == "a%26=x%3Dy&b=", "Form keys cannot inject parameters");

        const auto artifact = temp.path / "must-not-exist";
        const std::string literal = "$(touch " + artifact.string() + ") ; & | `printf injected`";
        const auto printed = run({"/usr/bin/printf", "%s", literal}, 2);
        check(printed.exit_code == 0 && printed.output == literal && !fs::exists(artifact),
              "Process arguments remain literal and never reach a shell");
        const auto output = run({executable, "--helper", "stderr"}, 2);
        check(output.exit_code == 7 && output.output == "public-output\n", "Exit status is retained and stderr is not captured");
        const auto begin = Clock::now();
        rejects([&] { run({executable, "--helper", "sleep"}, 1); }, "Process timeouts terminate and reap the child");
        check(Clock::now() - begin < std::chrono::seconds(2), "Process timeout stays bounded");
        rejects([&] { run({executable, "--helper", "flood"}, 2); }, "Unbounded process output is terminated");
        rejects([&] { run({"/usr/bin/printf", std::string("x\0y", 3)}, 1); }, "NUL bytes cannot truncate process arguments");

        auto fixed = receive("HTTP/1.1 200 OK\r\nContent-Length: 7\r\nSet-Cookie: id=a\r\nsEt-CoOkIe: other=b\r\n\r\n{\"a\":1}", 3);
        check(fixed.status == 200 && fixed.body == "{\"a\":1}" && fixed.all("SET-cookie").size() == 2,
              "Fragmented fixed-length responses preserve all cookies");
        auto chunked = receive("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2;extension=yes\r\nab\r\n3\r\ncde\r\n0\r\nX-Trace: done\r\n\r\n", 2);
        check(chunked.body == "abcde", "Chunked responses support fragments, extensions and trailers");
        check(receive("HTTP/1.0 200 OK\r\n\r\nclosed-body").body == "closed-body", "Close-delimited responses finish at EOF");
        check(receive("HTTP/1.1 204 No Content\r\n\r\n").body.empty(), "No-content responses return without waiting for a body");
        rejects_http("HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\nx", "Duplicate framing headers are rejected");
        rejects_http("HTTP/1.1 200 OK\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n", "CL/TE ambiguity is rejected");
        rejects_http("HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n", "Negative body lengths are rejected");
        rejects_http("HTTP/1.1 200 OK\r\nContent-Length: 999999999999999999999999999\r\n\r\n", "Length overflow is rejected");
        rejects_http("HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\n\r\n", "Responses above the body limit are rejected before allocation");
        rejects_http("HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nshort", "Truncated fixed bodies are rejected");
        rejects_http("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nabXX0\r\n\r\n", "Broken chunk delimiters are rejected");
        rejects_http("HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n", "Unsupported transfer encodings are rejected");
        rejects_http("HTTP/1.1 200 OK\r\nX-Long: " + std::string(9000, 'x') + "\r\n\r\n", "Oversized response header lines are bounded");
        rejects_http("HTTP/1.1 200 OK\r\n Content-Length: 0\r\n\r\n", "Obsolete folded headers are rejected");
        rejects_http("HTTP/1.1 20x invalid\r\n\r\n", "Malformed status codes are rejected");
        rejects([&] { http_request("GET", "/\r\nInjected: x", ""); }, "Request paths cannot inject headers");
        rejects([&] { http_request("GET", "/", "", {{"Host", "a\r\nInjected: x"}}); }, "Request values cannot inject headers");
        rejects([&] { http_request("GET", "/", "", {{"Host", "a"}, {"host", "b"}}); }, "Duplicate outbound Host headers are rejected");
        rejects([&] { http_request("POST", "/", "", {{"Content-Length", "2"}}); }, "Callers cannot override framing");
        {
            HttpPeer delayed("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", 1300);
            const auto started = Clock::now();
            rejects([&] { http_request("GET", "/", "", {}, delayed.port, 1); }, "HTTP reads obey their deadline");
            check(Clock::now() - started < std::chrono::milliseconds(1250), "HTTP deadline covers stalled peers");
            delayed.finish();
        }
        {
            HttpPeer peer("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
            http_request("POST", "/api", "x=1", {{"Host", "nas.local:15132"}, {"Content-Type", "application/x-www-form-urlencoded"}}, peer.port, 2);
            const auto request = peer.finish();
            check(request.find("Host: nas.local:15132\r\n") != std::string::npos &&
                  request.find("Content-Length: 3\r\n") != std::string::npos,
                  "The fixed loopback destination preserves the selected public Host and exact body size");
        }
        std::cout << "common runtime: " << checks << " checks passed\n";
        return 0;
    } catch (const std::exception& error) {
        std::cerr << "common test failed: " << error.what() << '\n';
        return 1;
    }
}
