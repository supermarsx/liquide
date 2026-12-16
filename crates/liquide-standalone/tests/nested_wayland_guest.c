/* A separate libwayland client used by the nested Linux desktop smoke test. */
#define _GNU_SOURCE
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#include <wayland-client.h>
#include "xdg-shell-client.h"

static struct wl_compositor *compositor;
static struct wl_shm *shm;
static struct xdg_wm_base *shell;
static int configured, presented;

static void global(void *data, struct wl_registry *registry, uint32_t name,
                   const char *interface, uint32_t version) {
    (void)data; (void)version;
    if (!strcmp(interface, "wl_compositor"))
        compositor = wl_registry_bind(registry, name, &wl_compositor_interface, 1);
    else if (!strcmp(interface, "wl_shm"))
        shm = wl_registry_bind(registry, name, &wl_shm_interface, 1);
    else if (!strcmp(interface, "xdg_wm_base"))
        shell = wl_registry_bind(registry, name, &xdg_wm_base_interface, 1);
}
static void global_remove(void *data, struct wl_registry *r, uint32_t name) {
    (void)data; (void)r; (void)name;
}
static void ping(void *data, struct xdg_wm_base *base, uint32_t serial) {
    (void)data;
    xdg_wm_base_pong(base, serial);
}
static void configure(void *data, struct xdg_surface *surface, uint32_t serial) {
    (void)data;
    xdg_surface_ack_configure(surface, serial);
    configured = 1;
}
static void done(void *data, struct wl_callback *callback, uint32_t when) {
    (void)data; (void)when;
    presented = 1;
    wl_callback_destroy(callback);
}
static void toplevel_configure(void *data, struct xdg_toplevel *top, int32_t w,
                               int32_t h, struct wl_array *state) {
    (void)data; (void)top; (void)w; (void)h; (void)state;
}
static void close_window(void *data, struct xdg_toplevel *top) {
    (void)data; (void)top;
    exit(4);
}
static void shm_format(void *data, struct wl_shm *obj, uint32_t fmt) {
    (void)data; (void)obj; (void)fmt;
}
static void buffer_release(void *data, struct wl_buffer *obj) {
    (void)data; (void)obj;
}

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    static const struct wl_registry_listener registry_listener = {global, global_remove};
    static const struct xdg_wm_base_listener shell_listener = {ping};
    static const struct xdg_surface_listener surface_listener = {configure};
    static const struct wl_callback_listener frame_listener = {done};
    static const struct xdg_toplevel_listener top_listener = {
        .configure = toplevel_configure, .close = close_window,
    };
    static const struct wl_shm_listener shm_listener = {shm_format};
    static const struct wl_buffer_listener buffer_listener = {buffer_release};
    struct wl_display *display = wl_display_connect(NULL);
    if (!display) return 3;
    struct wl_registry *registry = wl_display_get_registry(display);
    wl_registry_add_listener(registry, &registry_listener, NULL);
    if (wl_display_roundtrip(display) < 0 || !compositor || !shm || !shell) return 3;
    wl_shm_add_listener(shm, &shm_listener, NULL);
    xdg_wm_base_add_listener(shell, &shell_listener, NULL);
    struct wl_surface *surface = wl_compositor_create_surface(compositor);
    struct xdg_surface *xdg = xdg_wm_base_get_xdg_surface(shell, surface);
    xdg_surface_add_listener(xdg, &surface_listener, NULL);
    struct xdg_toplevel *top = xdg_surface_get_toplevel(xdg);
    xdg_toplevel_add_listener(top, &top_listener, NULL);
    wl_surface_commit(surface);
    while (!configured && wl_display_dispatch(display) >= 0) {}
    if (!configured) return 3;

    const int width = 128, height = 96, stride = width * 4, length = stride * height;
    int fd = memfd_create("liquide-smoke", MFD_CLOEXEC);
    if (fd < 0 || ftruncate(fd, length)) return 3;
    uint32_t *pixels = mmap(NULL, length, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (pixels == MAP_FAILED) return 3;
    for (int y = 0; y < height; y++)
        for (int x = 0; x < width; x++)
            pixels[y * width + x] = x < width / 2 ? 0x0013E77BU : 0x00F1239DU;
    struct wl_shm_pool *pool = wl_shm_create_pool(shm, fd, length);
    struct wl_buffer *buffer = wl_shm_pool_create_buffer(pool, 0, width, height, stride, WL_SHM_FORMAT_XRGB8888);
    wl_buffer_add_listener(buffer, &buffer_listener, NULL);
    wl_shm_pool_destroy(pool);
    close(fd);
    wl_surface_attach(surface, buffer, 0, 0);
    wl_surface_damage(surface, 0, 0, width, height);
    struct wl_callback *callback = wl_surface_frame(surface);
    wl_callback_add_listener(callback, &frame_listener, NULL);
    wl_surface_commit(surface);
    while (!presented && wl_display_dispatch(display) >= 0) {}
    if (!presented) return 3;
    puts("guest frame presented");
    fflush(stdout);
    while (access(argv[1], F_OK) == -1 && errno == ENOENT) usleep(10000);
    wl_surface_attach(surface, NULL, 0, 0);
    wl_surface_commit(surface);
    if (wl_display_roundtrip(display) < 0) return 3;
    wl_buffer_destroy(buffer);
    xdg_toplevel_destroy(top);
    xdg_surface_destroy(xdg);
    wl_surface_destroy(surface);
    wl_display_roundtrip(display);
    wl_display_disconnect(display);
    munmap(pixels, length);
    return 0;
}
