#pragma once

#include "json11.hpp"
#include <chrono>
#include <filesystem>
#include <optional>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>
#include <sys/types.h>

namespace cloudsync {
namespace fs = std::filesystem;
using Json = json11::Json;
using Headers = std::vector<std::pair<std::string, std::string>>;

std::string read_file(const fs::path& path, std::size_t limit = 1024 * 1024);
void write_atomic(const fs::path& path, const std::string& data, mode_t mode = 0600);
std::string random_token(std::size_t bytes = 32);
std::optional<uid_t> owner_uid(const fs::path& path);
Json parse_json(const std::string& data);
std::string url_encode(const std::string& value);
std::string form_encode(const Headers& fields);
std::string lower_ascii(std::string value);

struct ProcessResult {
    int exit_code;
    std::string output;
};
// Executes argv directly; captures bounded stdout, discards stderr, enforces timeout.
ProcessResult run(const std::vector<std::string>& argv, int timeout_seconds = 30);
void run_required(const std::vector<std::string>& argv, int timeout_seconds = 30);

struct HttpResponse {
    int status = 0;
    Headers headers;
    std::string body;
    std::vector<std::string> all(const std::string& name) const;
};
// Fixed loopback destination. No user-supplied hosts, redirects, proxies or TLS bypass.
HttpResponse http_request(const std::string& method, const std::string& path,
                          const std::string& body, const Headers& headers = {},
                          unsigned short port = 15132, int timeout_seconds = 12);

int gateway_main(int argc, char** argv);
int configure_main(int argc, char** argv);
int runtime_main(int argc, char** argv);
} // namespace cloudsync
