// The gateway's implementation is included only in this dedicated test translation unit,
// allowing direct checks of internal policy and ticket expiry without exposing a production API.
#ifndef CLOUDSYNC_GATEWAY_TEST
#error "Build the gateway test with CLOUDSYNC_GATEWAY_TEST; never enable this macro for release builds."
#endif
#include "../src/gateway.cpp"

#include <future>
#include <functional>
#include <fstream>

namespace {
int checks = 0;
void check(bool condition, const char* expression) {
    ++checks;
    if (!condition) throw std::runtime_error(std::string("test failed: ") + expression);
}
#define CHECK(expression) check((expression), #expression)

void rejects(const std::string& input, int code = 400) {
    bool rejected = false;
    try { (void)cloudsync::parse_headers(input); }
    catch (const cloudsync::HttpError& error) { rejected = error.status == code; }
    CHECK(rejected);
}

void run_tests() {
    using namespace cloudsync;
    CHECK(management_origin("NAS.Example:5666") == std::optional<std::string>("http://nas.example:15132"));
    CHECK(management_origin("[2001:db8::1]:5666") == std::optional<std::string>("http://[2001:db8::1]:15132"));
    CHECK(management_origin("192.0.2.10") == std::optional<std::string>("http://192.0.2.10:15132"));
    for (const auto& input : {"bad@host", "a/b", "a?b", "a#b", "a:999999", "a:", "a\\b", "a b", "", "[::1]evil", "[::1%eth0]", "::1", "a\r\nb"})
        CHECK(!management_origin(input));
    CHECK(canonical_ip("2001:db8::1") == std::optional<std::string>("2001:db8::1"));
    CHECK(canonical_ip("127.0.0.1") == std::optional<std::string>("127.0.0.1"));
    CHECK(!canonical_ip("127.0.0.1:123"));
    CHECK(!canonical_ip("fe80::1%eth0"));
    CHECK(!canonical_ip("localhost"));
    auto good = parse_headers("GET /app/cloudsync-native/?x=1 HTTP/1.1\r\nHost: NAS\r\nX-Trim-Userid: 1000\r\nX-Trim-Isadmin: true\r\n\r\n");
    CHECK(good.target == "/app/cloudsync-native/?x=1");
    CHECK(trusted_gateway(0, 0, 1000, good));
    CHECK(!trusted_gateway(1001, 0, 1000, good));
    CHECK(!trusted_gateway(0, 0, 1001, good));
    good.headers.emplace_back("x-trim-isadmin", "true");
    CHECK(!trusted_gateway(0, 0, 1000, good));
    rejects("GET / HTTP/1.1\r\nHost: nas\r\nhOSt: other\r\n\r\n");
    rejects("GET / HTTP/1.1\r\nHost: nas\r\nX-Trim-Userid: 1000\r\nx-trim-userid: 1000\r\n\r\n");
    rejects("POST / HTTP/1.1\r\nHost: nas\r\nContent-Length: 43\r\nContent-Length: 43\r\n\r\n");
    rejects("POST / HTTP/1.1\r\nHost: nas\r\nOrigin: http://nas:15132\r\norigin: http://nas:15132\r\n\r\n");
    rejects("POST / HTTP/1.1\r\nHost: nas\r\nTransfer-Encoding: chunked\r\n\r\n");
    rejects("GET / HTTP/1.1\r\nHost : nas\r\n\r\n");
    rejects("GET / HTTP/1.1\r\nHost: nas\r\n folded-header\r\n\r\n");
    rejects("GET http://nas/ HTTP/1.1\r\nHost: nas\r\n\r\n");
    rejects("GET / HTTP/1.1\r\n\r\n");
    rejects("GET / HTTP/1.1\r\nHost: nas\r\nControl: a\nb\r\n\r\n");
    std::string many = "GET / HTTP/1.1\r\nHost: nas\r\n";
    for (int i = 0; i < 50; ++i) many += "X-" + std::to_string(i) + ": a\r\n";
    rejects(many + "\r\n", 431);
    TicketStore tickets;
    const auto now = Clock::now();
    auto token = tickets.issue("http://nas:15132", now);
    CHECK(token && token->size() == 43);
    CHECK(!tickets.take(*token, "http://attacker:15132", now));
    CHECK(tickets.take(*token, "http://nas:15132", now));
    CHECK(!tickets.take(*token, "http://nas:15132", now));
    auto expired = tickets.issue("http://nas:15132", now);
    CHECK(!tickets.take(*expired, "http://nas:15132", now + std::chrono::seconds(30)));
    CHECK(tickets.issue("http://nas:15132", now + std::chrono::seconds(31)).has_value());
    TicketStore capacity;
    for (std::size_t i = 0; i < 64; ++i) CHECK(capacity.issue("http://nas:15132", now).has_value());
    CHECK(!capacity.issue("http://nas:15132", now));
    CHECK(capacity.issue("http://nas:15132", now + std::chrono::seconds(30)).has_value());
    TicketStore concurrent;
    std::vector<std::future<bool>> races;
    auto single = concurrent.issue("http://nas:15132", now);
    for (int i = 0; i < 16; ++i)
        races.push_back(std::async(std::launch::async, [&] { return concurrent.take(*single, "http://nas:15132", now); }));
    int successes = 0;
    for (auto& race : races) if (race.get()) ++successes;
    CHECK(successes == 1);
    int descriptors[2];
    CHECK(::socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0, descriptors) == 0);
    Fd sender(descriptors[0]), receiver(descriptors[1]);
    const std::string oversized = "POST /fnos-sso/consume HTTP/1.1\r\nHost: nas\r\nContent-Length: 44\r\n\r\n";
    CHECK(::send(sender.get(), oversized.data(), oversized.size(), MSG_NOSIGNAL) == static_cast<ssize_t>(oversized.size()));
    bool body_rejected = false;
    try { (void)read_request(receiver.get(), Clock::now() + std::chrono::seconds(1)); }
    catch (const HttpError& error) { body_rejected = error.status == 413; }
    CHECK(body_rejected);
    std::cout << "gateway unit checks: " << checks << " passed\n";
}

std::string receive_all(int descriptor, cloudsync::Deadline deadline = cloudsync::Clock::now() + std::chrono::seconds(3)) {
    std::string response;
    std::array<char, 4096> buffer{};
    for (;;) {
        if (!cloudsync::wait_io(descriptor, POLLIN, deadline)) throw std::runtime_error("test response timed out");
        auto count = ::recv(descriptor, buffer.data(), buffer.size(), 0);
        if (count == 0) return response;
        if (count < 0) {
            if (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) continue;
            if (errno == ECONNRESET) return response;
            throw std::runtime_error("test response read failed");
        }
        response.append(buffer.data(), static_cast<std::size_t>(count));
        if (response.size() > 65536) throw std::runtime_error("test response too large");
    }
}

std::string exchange(cloudsync::Gateway& gateway, const std::string& raw, uid_t peer = ::geteuid()) {
    int descriptors[2];
    if (::socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0, descriptors) < 0)
        throw std::runtime_error("cannot create test socket pair");
    cloudsync::Fd client(descriptors[0]), server(descriptors[1]);
    ucred observed{};
    socklen_t length = sizeof(observed);
    CHECK(::getsockopt(server.get(), SOL_SOCKET, SO_PEERCRED, &observed, &length) == 0);
    CHECK(observed.uid == ::geteuid());
    if (!gateway.enqueue(server.get(), peer)) throw std::runtime_error("unexpected full test queue");
    server.release();
    CHECK(::send(client.get(), raw.data(), raw.size(), MSG_NOSIGNAL) == static_cast<ssize_t>(raw.size()));
    return receive_all(client.get());
}

int response_status(const std::string& response) {
    if (response.size() < 12 || response.rfind("HTTP/1.1 ", 0) != 0) throw std::runtime_error("invalid test response");
    return std::stoi(response.substr(9, 3));
}

void worker_tests(unsigned short port, const cloudsync::fs::path& owner_path) {
    using namespace cloudsync;
    if (::geteuid() == 0) throw std::runtime_error("worker sandbox requires a non-root user");
    Policy policy;
    policy.sandbox = true;
    policy.gateway_peer = ::geteuid();
    policy.nginx_peer = ::geteuid();
    policy.upstream_port = port;
    policy.request_timeout = std::chrono::milliseconds(800);
    Gateway gateway(policy, owner_path, ::geteuid(), "only-a-test-secret");
    auto launch = [&](const std::string& extra = "", uid_t peer = ::geteuid()) {
        return exchange(gateway, "GET /app/cloudsync-native/ HTTP/1.1\r\nHost: NAS.Example:5666\r\nX-Trim-Userid: " +
            std::to_string(::geteuid()) + "\r\nX-Trim-Isadmin: true\r\n" + extra + "\r\n", peer);
    };
    auto token = [&] {
        const auto response = launch();
        CHECK(response_status(response) == 303);
        const std::string marker = "Location: http://nas.example:15132/fnos-sso#";
        const auto start = response.find(marker);
        CHECK(start != std::string::npos);
        return response.substr(start + marker.size(), 43);
    };
    auto consume = [&](const std::string& value, const std::string& origin = "http://nas.example:15132", const std::string& agent = "gateway-worker-test", uid_t peer = ::geteuid()) {
        return exchange(gateway, "POST /fnos-sso/consume HTTP/1.1\r\nHost: nas.example:15132\r\nContent-Length: " +
            std::to_string(value.size()) + "\r\nOrigin: " + origin + "\r\nX-CloudSync-Client: 192.0.2.20\r\nUser-Agent: " + agent + "\r\n\r\n" + value, peer);
    };
    CHECK(response_status(exchange(gateway, "GET / HTTP/1.1\r\nHost: nas.example\r\n\r\n")) == 403);
    CHECK(response_status(launch("", ::geteuid() + 1)) == 403);
    CHECK(response_status(launch("x-trim-userid: " + std::to_string(::geteuid()) + "\r\n")) == 400);
    CHECK(response_status(launch("Host: second.example\r\n")) == 400);
    auto one = token();
    CHECK(response_status(consume(one, "http://wrong-origin:15132")) == 403);
    CHECK(response_status(consume(one, "http://nas.example:15132", "gateway-worker-test", ::geteuid() + 1)) == 403);
    auto logged_in = consume(one);
    CHECK(response_status(logged_in) == 204);
    CHECK(logged_in.find("Set-Cookie: id=mock-native-session") != std::string::npos);
    CHECK(logged_in.find("Cache-Control: no-store") != std::string::npos);
    CHECK(response_status(consume(one)) == 403);
    auto bad_login = token();
    CHECK(response_status(consume(bad_login, "http://nas.example:15132", "gateway-force-failure")) == 502);
    CHECK(response_status(consume(bad_login)) == 403);
    std::vector<int> slow;
    for (int i = 0; i < 16; ++i) {
        int pair[2];
        CHECK(::socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0, pair) == 0);
        Fd server(pair[1]);
        CHECK(gateway.enqueue(server.get(), ::geteuid()));
        server.release();
        slow.push_back(pair[0]);
        const std::string partial = "GET / HTTP/1.1\r\nHost: ";
        CHECK(::send(pair[0], partial.data(), partial.size(), MSG_NOSIGNAL) == static_cast<ssize_t>(partial.size()));
    }
    int overflow_pair[2];
    CHECK(::socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0, overflow_pair) == 0);
    Fd overflow_client(overflow_pair[0]), overflow_server(overflow_pair[1]);
    CHECK(!gateway.enqueue(overflow_server.get(), ::geteuid()));
    for (int descriptor : slow) {
        Fd client(descriptor);
        CHECK(response_status(receive_all(client.get())) == 408);
    }
    CHECK(response_status(launch()) == 303);
    auto delayed = token();
    auto inflight = std::async(std::launch::async, [&] { return consume(delayed, "http://nas.example:15132", "gateway-delay"); });
    std::this_thread::sleep_for(std::chrono::milliseconds(150));
    write_atomic(owner_path, "revoked\n", 0600);
    CHECK(!gateway.owner_valid());
    CHECK(response_status(inflight.get()) == 403);
    write_atomic(owner_path, std::to_string(::geteuid()) + "\n", 0600);
    CHECK(gateway.owner_valid());
    auto expires = token();
    std::cout << "gateway workers: checking real 30-second ticket expiry...\n" << std::flush;
    std::this_thread::sleep_for(std::chrono::milliseconds(30100));
    CHECK(response_status(consume(expires)) == 403);
    std::vector<std::string> tickets;
    for (int i = 0; i < 64; ++i) tickets.push_back(token());
    CHECK(response_status(launch()) == 503);
    CHECK(response_status(consume(tickets.front())) == 204);
    CHECK(response_status(launch()) == 303);
    const auto private_path = owner_path.parent_path() / "private-secret";
    const auto link_path = owner_path.parent_path() / "private-link";
    write_atomic(private_path, "test-private-password", 0600);
    fs::create_symlink(private_path, link_path);
    bool link_rejected = false;
    try { (void)private_file(link_path, ::geteuid(), true); } catch (const std::exception&) { link_rejected = true; }
    CHECK(link_rejected && fs::exists(private_path));
    CHECK(::chmod(private_path.c_str(), 0644) == 0);
    bool mode_rejected = false;
    try { (void)private_file(private_path, ::geteuid(), true); } catch (const std::exception&) { mode_rejected = true; }
    CHECK(mode_rejected && fs::exists(private_path));
    CHECK(::chmod(private_path.c_str(), 0600) == 0);
    CHECK(private_file(private_path, ::geteuid(), true) == "test-private-password");
    CHECK(!fs::exists(private_path));
    fs::remove(link_path);
    gateway.stop();
    std::cout << "gateway worker integration checks: " << checks << " passed (socketpair + loopback HTTP)\n";
}
} // namespace

int main(int argc, char** argv) {
    ::signal(SIGPIPE, SIG_IGN);
    try {
        if (argc > 1 && std::string(argv[1]) == "gateway") return cloudsync::gateway_main(argc - 1, argv + 1);
        if (argc == 4 && std::string(argv[1]) == "worker-tests") {
            worker_tests(static_cast<unsigned short>(std::stoul(argv[2])), argv[3]);
            return 0;
        }
        run_tests();
        return 0;
    } catch (const std::exception& error) {
        std::cerr << error.what() << '\n';
        return 1;
    }
}
