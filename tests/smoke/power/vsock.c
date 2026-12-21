#include <arpa/inet.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <unistd.h>

struct vm_address {
    unsigned short family, reserved;
    unsigned int port, cid;
    unsigned char padding[4];
};

static void relay(int client) {
    int server = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in local = { .sin_family = AF_INET, .sin_port = htons(8081),
                                 .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    if (connect(server, (struct sockaddr *)&local, sizeof(local))) return;
    struct pollfd pair[] = {{client, POLLIN, 0}, {server, POLLIN, 0}};
    while (poll(pair, 2, 30000) > 0) {
        for (int i = 0; i < 2; i++) {
            if (!pair[i].revents) continue;
            char buf[32768];
            ssize_t n = read(pair[i].fd, buf, sizeof(buf));
            if (n <= 0) return;
            for (ssize_t at = 0; at < n;) {
                ssize_t sent = write(pair[1-i].fd, buf + at, n - at);
                if (sent <= 0) return;
                at += sent;
            }
        }
    }
}

int main(void) {
    signal(SIGCHLD, SIG_IGN);
    int listener = socket(AF_VSOCK, SOCK_STREAM, 0);
    struct vm_address address = {AF_VSOCK, 0, 9000, ~0U, {0}};
    if (listener < 0 || bind(listener, (struct sockaddr *)&address, sizeof(address)) || listen(listener, 20)) {
        perror("listen vsock");
        return 1;
    }
    for (;;) {
        int client = accept(listener, NULL, NULL);
        if (client < 0) return 1;
        if (fork() == 0) {
            close(listener);
            relay(client);
            _exit(0);
        }
        close(client);
    }
}
