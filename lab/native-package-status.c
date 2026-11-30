#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/vfs.h>
#include <sys/wait.h>
#include <unistd.h>

/* Map the DSM status queries to the mounted volume and original daemon. */
int main(int argc, char *argv[])
{
    if (argc != 5 || strcmp(argv[1], "show") != 0) {
        return 2;
    }
    if (strcmp(argv[2], "-p") == 0 && strcmp(argv[3], "Job") == 0 &&
        strcmp(argv[4], "syno-packages.target") == 0) {
        puts("Job=");
        return 0;
    }
    if (strcmp(argv[2], "--property") != 0 || strcmp(argv[3], "ActiveState") != 0) {
        return 2;
    }
    if (strcmp(argv[4], "syno-volume") == 0) {
        struct statfs volume;
        int ready = statfs("/volume1", &volume) == 0 && volume.f_type == 0x9123683e &&
                    access("/run/synostorage/volumetab", R_OK) == 0;
        puts(ready ? "ActiveState=active" : "ActiveState=inactive");
        return 0;
    }
    if (strcmp(argv[4], "pkgctl-CloudSync.service") != 0) {
        return 2;
    }

    const char *starter = "/var/packages/CloudSync/target/bin/cloud-sync-starter";
    pid_t child = fork();
    if (child < 0) {
        return 1;
    }
    if (child == 0) {
        int output = open("/dev/null", O_WRONLY | O_CLOEXEC);
        if (output < 0 || dup2(output, STDOUT_FILENO) < 0) {
            _exit(1);
        }
        execl(starter, starter, "--status", (char *)NULL);
        _exit(1);
    }

    int status;
    pid_t waited;
    do {
        waited = waitpid(child, &status, 0);
    } while (waited < 0 && errno == EINTR);
    if (waited < 0 || !WIFEXITED(status)) {
        return 1;
    }
    int result = WEXITSTATUS(status);
    if (result != 0 && result != 3) {
        return 1;
    }
    puts(result == 0 ? "ActiveState=active" : "ActiveState=inactive");
    return 0;
}
