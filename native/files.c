// Private POSIX/Linux filesystem operations for same-directory replacement.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdint.h>
#include <sys/types.h>
#include <sys/xattr.h>
#include <unistd.h>

int anbai_fs_open_directory(const char *path) {
    return open(path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
}
int anbai_fs_open_source(int directory, const char *name) {
    return openat(directory, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);
}
int anbai_fs_create_temporary(int directory, const char *name) {
    return openat(directory, name, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
}
int anbai_fs_has_xattrs(int fd) {
    ssize_t size = flistxattr(fd, NULL, 0);
    return size < 0 ? -1 : size != 0;
}
uint32_t anbai_fs_euid(void) {
    return (uint32_t)geteuid();
}
int anbai_fs_replace(int directory, const char *from, const char *to) {
    return renameat(directory, from, directory, to);
}
int anbai_fs_unlink(int directory, const char *name) {
    return unlinkat(directory, name, 0);
}
