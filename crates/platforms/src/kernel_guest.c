/* PID 1 for easypp's ARM64 module smoke test. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

struct module {
    char *file;
    struct module *next;
};

static void finish(bool passed)
{
    puts(passed ? "easypp kernel smoke test: PASS" : "easypp kernel smoke test: FAIL");
    fflush(NULL);
    reboot(RB_POWER_OFF);
    for (;;)
        pause();
}

static bool run_client(void)
{
    if (access("/client", F_OK) < 0) {
        if (errno == ENOENT)
            return true;
        perror("/client");
        return false;
    }

    puts("easypp guest program: BEGIN");
    fflush(NULL);
    pid_t child = fork();
    if (child == 0) {
        execl("/client", "client", (char *)NULL);
        perror("/client");
        _exit(127);
    }
    int status;
    pid_t waited;
    if (child < 0) {
        perror("fork");
        waited = -1;
    } else {
        do {
            waited = waitpid(child, &status, 0);
        } while (waited < 0 && errno == EINTR);
        if (waited < 0)
            perror("waitpid");
        else if (WIFSIGNALED(status))
            fprintf(stderr, "Guest program killed by signal %d\n", WTERMSIG(status));
        else if (WIFEXITED(status) && WEXITSTATUS(status) != 0)
            fprintf(stderr, "Guest program exited with status %d\n", WEXITSTATUS(status));
    }
    /* A client may exit without printing a final newline. */
    puts("\neasypp guest program: END");
    return waited > 0 && WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

int main(void)
{
    /* Reopen the console for kernels that couldn't open it before starting init. */
    mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
    int console = open("/dev/console", O_RDWR);
    if (console >= 0) {
        for (int fd = 0; fd < 3; ++fd)
            dup2(console, fd);
        if (console > 2)
            close(console);
    }

    FILE *list = fopen("/modules.list", "r");
    if (!list) {
        perror("/modules.list");
        finish(false);
    }
    struct module *pending = NULL;
    struct module **tail = &pending;
    char *file = NULL;
    size_t capacity = 0;
    while (getline(&file, &capacity, list) >= 0) {
        file[strcspn(file, "\n")] = '\0';
        struct module *module = calloc(1, sizeof(*module));
        if (!module || !(module->file = strdup(file)))
            finish(false);
        *tail = module;
        tail = &module->next;
    }
    if (ferror(list) || !pending)
        finish(false);
    fclose(list);
    free(file);

    struct module *loaded = NULL;
    while (pending) {
        bool progress = false;
        for (struct module **next = &pending; *next;) {
            struct module *module = *next;
            int fd = open(module->file, O_RDONLY);
            if (fd < 0) {
                perror(module->file);
                finish(false);
            }
            int result = syscall(SYS_finit_module, fd, "", 0);
            int error = errno;
            close(fd);
            if (result == 0) {
                printf("Loaded %s\n", module->file);
                *next = module->next;
                module->next = loaded;
                loaded = module;
                progress = true;
            } else if (error == ENOENT) {
                /* The kernel also returns ENOENT for unresolved module symbols. */
                next = &module->next;
            } else {
                fprintf(stderr, "Cannot load %s: %s\n", module->file, strerror(error));
                finish(false);
            }
        }
        if (!progress) {
            fprintf(stderr, "Cannot resolve dependencies or initialize %s\n", pending->file);
            finish(false);
        }
    }

    bool passed = run_client();
    for (struct module *module = loaded; module; module = module->next) {
        char *name = strrchr(module->file, '/') + 1;
        name[strlen(name) - 3] = '\0'; /* Strip .ko. */
        for (char *p = name; *p; ++p)
            if (*p == '-')
                *p = '_';
        if (syscall(SYS_delete_module, name, O_NONBLOCK) < 0) {
            perror(name);
            finish(false);
        }
        printf("Unloaded %s\n", name);
    }
    finish(passed);
}
