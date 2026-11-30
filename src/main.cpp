#include "common.hpp"
#include <iostream>
#include <signal.h>

int main(int argc, char** argv) {
    ::signal(SIGPIPE, SIG_IGN);
    try {
        if (argc > 1) {
            const std::string command = argv[1];
            if (command == "gateway") return cloudsync::gateway_main(argc - 1, argv + 1);
            if (command == "configure") return cloudsync::configure_main(argc - 1, argv + 1);
            if (command == "runtime") return cloudsync::runtime_main(argc - 1, argv + 1);
            if (command == "--version") { std::cout << "cloudsync-native 0.2.1-dev\n"; return 0; }
        }
        std::cerr << "Usage: cloudsync-native gateway SOCKET PASSWORD OWNER\n"
                     "       cloudsync-native configure ROOT STATE SHARE\n"
                     "       cloudsync-native runtime APP SHARE STATE PACKAGE_VAR\n";
        return 2;
    } catch (const std::exception& error) {
        std::cerr << "Cloud Sync: " << error.what() << '\n';
        return 1;
    }
}
