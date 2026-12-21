/* X11 Present measurements for exactly one XID on this local display.
 * Observe-only never draws to the target. The optional generated stimulus
 * uses its OWN EGL window. No pixels, input, account or title are read. */
#define _POSIX_C_SOURCE 200809L
#include <EGL/egl.h>
#include <GLES2/gl2.h>
#include <X11/Xlib.h>
#include <X11/Xutil.h>
#include <X11/Xatom.h>
#include <xcb/xcb.h>
#include <xcb/present.h>
#include <xcb/dri3.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <limits.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

static uint64_t now_ns(void)
{
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t)) return 0;
    return (uint64_t)t.tv_sec * UINT64_C(1000000000) + (uint64_t)t.tv_nsec;
}

static int kms_exec(xcb_connection_t *c, xcb_screen_t *screen, char *n, char *ms)
{
    xcb_dri3_open_reply_t *r = xcb_dri3_open_reply(c, xcb_dri3_open(c, screen->root, 0), NULL);
    if (!r || r->nfd != 1) { free(r); fputs("no DRI3 measurement FD\n", stderr); return 1; }
    int *fds = xcb_dri3_open_reply_fds(c, r);
    int fd = fds ? fds[0] : -1;
    free(r);
    if (fd < 3 || fcntl(fd, F_SETFD, 0)) return 1;
    char path[PATH_MAX], fd_arg[24];
    ssize_t len = readlink("/proc/self/exe", path, sizeof(path) - 1);
    if (len <= 0 || (size_t)len >= sizeof(path) - 1) return 1;
    path[len] = 0;
    char *name = strrchr(path, '/');
    if (!name || (size_t)(name + 1 - path) + sizeof("odin3-planes") > sizeof(path)) return 1;
    strcpy(name + 1, "odin3-planes");
    snprintf(fd_arg, sizeof(fd_arg), "%d", fd);
    xcb_disconnect(c);
    execl(path, path, "--flip-trace", "--samples", n, "--interval-ms", ms, "--drm-fd", fd_arg, (char *)NULL);
    perror("exec odin3-planes");
    return 1;
}

struct stimulus {
    Display *x;
    Window win;
    EGLDisplay egl;
    EGLSurface surface;
    EGLContext context;
};

static int make_window(struct stimulus *s)
{
    s->x = XOpenDisplay(NULL);
    if (!s->x) return 0;
    int i = DefaultScreen(s->x);
    s->egl = eglGetDisplay((EGLNativeDisplayType)s->x);
    if (s->egl == EGL_NO_DISPLAY || !eglInitialize(s->egl, NULL, NULL) ||
            !eglBindAPI(EGL_OPENGL_ES_API)) return 0;
    EGLint attrs[] = { EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
                       EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_NONE };
    EGLConfig cfg;
    EGLint count, visual;
    if (!eglChooseConfig(s->egl, attrs, &cfg, 1, &count) || count != 1 ||
            !eglGetConfigAttrib(s->egl, cfg, EGL_NATIVE_VISUAL_ID, &visual)) return 0;
    XVisualInfo vi = { .visualid = (VisualID)visual, .screen = i };
    int nvis;
    XVisualInfo *info = XGetVisualInfo(s->x, VisualIDMask | VisualScreenMask, &vi, &nvis);
    if (!info || nvis != 1) { if (info) XFree(info); return 0; }
    Window root = RootWindow(s->x, i);
    XSetWindowAttributes wa = { .border_pixel = 0, .colormap = XCreateColormap(s->x, root, info->visual, AllocNone) };
    s->win = XCreateWindow(s->x, root, 0, 0, DisplayWidth(s->x,i), DisplayHeight(s->x,i),
                           0, info->depth, InputOutput, info->visual, CWColormap | CWBorderPixel, &wa);
    XFree(info);
    if (!s->win) return 0;
    Atom full = XInternAtom(s->x, "_NET_WM_STATE_FULLSCREEN", False);
    unsigned long pid = (unsigned long)getpid();
    XChangeProperty(s->x,s->win,XInternAtom(s->x,"_NET_WM_STATE",False),XA_ATOM,
                    32,PropModeReplace,(unsigned char *)&full,1);
    XChangeProperty(s->x,s->win,XInternAtom(s->x,"_NET_WM_PID",False),XA_CARDINAL,
                    32,PropModeReplace,(unsigned char *)&pid,1);
    XClassHint cls = { "odin3-xwayland-present", "Odin3PresentProbe" };
    XSetClassHint(s->x, s->win, &cls);
    XStoreName(s->x,s->win,"Odin 3 Xwayland presentation probe");
    XMapWindow(s->x,s->win);
    XSync(s->x,False);
    EGLint ctx[] = { EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE };
    s->context = eglCreateContext(s->egl,cfg,EGL_NO_CONTEXT,ctx);
    s->surface = eglCreateWindowSurface(s->egl,cfg,(EGLNativeWindowType)s->win,NULL);
    return s->context != EGL_NO_CONTEXT && s->surface != EGL_NO_SURFACE &&
        eglMakeCurrent(s->egl,s->surface,s->surface,s->context) && eglSwapInterval(s->egl,1);
}

int main(int argc, char **argv)
{
    if (geteuid() == 0) return 2;
    const char *display = getenv("DISPLAY");
    if (!display || (*display != ':' && strncmp(display, "unix:", 5)
                                        && strncmp(display, "unix/:", 6))) {
        fputs("requires a local X display\n", stderr); return 2;
    }
    int sn = 0;
    xcb_connection_t *c = xcb_connect(NULL, &sn);
    if (!c || xcb_connection_has_error(c)) return 1;
    struct sockaddr_storage peer;
    socklen_t plen = sizeof(peer);
    if (getpeername(xcb_get_file_descriptor(c),(struct sockaddr *)&peer,&plen)
            || peer.ss_family != AF_UNIX) return 1;
    xcb_screen_iterator_t it = xcb_setup_roots_iterator(xcb_get_setup(c));
    for (int i=0; i<sn && it.rem; ++i) xcb_screen_next(&it);
    if (!it.rem) return 1;
    if (argc == 4 && !strcmp(argv[1],"--kms-sampler")) return kms_exec(c,it.data,argv[2],argv[3]);
    int own = argc == 2 && !strcmp(argv[1],"--own");
    if (!own && (argc != 3 || strcmp(argv[1],"--observe"))) return 2;
    const xcb_query_extension_reply_t *ext = xcb_get_extension_data(c,&xcb_present_id);
    xcb_present_query_version_reply_t *ver = xcb_present_query_version_reply(c,
            xcb_present_query_version(c,1,0),NULL);
    if (!ver || ver->major_version < 1 || !ext || !ext->present) return 1;
    free(ver);
    struct stimulus s = {0};
    xcb_window_t win;
    if (own) {
        if (!make_window(&s)) { fputs("private EGL window unavailable\n",stderr); return 1; }
        win = (xcb_window_t)s.win;
    } else {
        char *end;
        errno = 0;
        unsigned long v = strtoul(argv[2], &end, 0);
        if (errno || !v || v > UINT32_MAX || *end) return 2;
        win = (xcb_window_t)v;
    }
    xcb_present_event_t eid = xcb_generate_id(c);
    xcb_generic_error_t *error = xcb_request_check(c,xcb_present_select_input_checked(c,eid,win,
            XCB_PRESENT_EVENT_MASK_COMPLETE_NOTIFY));
    if (error) { free(error); return 1; }
    printf("{\"state\":\"ready\",\"xid\":%u,\"owned\":%s}\n",win,own?"true":"false");
    fflush(stdout);
    uint64_t start = now_ns();
    struct pollfd f = {xcb_get_file_descriptor(c),POLLIN,0};
    for (unsigned frame = 0; now_ns() - start < UINT64_C(8000000000); ++frame) {
        if (own) {
            /* Alternate restrained dark colors; never read or draw game pixels. */
            glClearColor((frame&1)?0.13f:0.15f,0.14f,0.15f,1.0f);
            glClear(GL_COLOR_BUFFER_BIT);
            if (!eglSwapBuffers(s.egl,s.surface)) return 1;
        } else if (poll(&f,1,20) < 0 && errno != EINTR) return 1;
        xcb_generic_event_t *e;
        while ((e = xcb_poll_for_event(c)) != NULL) {
            if ((e->response_type & 0x7f) == XCB_GE_GENERIC) {
                xcb_present_complete_notify_event_t *v = (xcb_present_complete_notify_event_t *)e;
                if (v->extension == ext->major_opcode && v->event_type == XCB_PRESENT_COMPLETE_NOTIFY &&
                        v->event == eid && v->window == win && v->kind == XCB_PRESENT_COMPLETE_KIND_PIXMAP) {
                    /* UST is server microseconds, not wp_presentation. The
                     * collector must prove its epoch against real DRM samples. */
                    printf("{\"source\":\"xcb_present\",\"kind\":\"pixmap\",\"xid\":%u,"
                           "\"mode\":\"%s\",\"serial\":%u,\"msc\":%" PRIu64 ","
                           "\"ust\":%" PRIu64 ",\"received_ns\":%" PRIu64 "}\n",win,
                           v->mode == XCB_PRESENT_COMPLETE_MODE_FLIP ? "flip" :
                           v->mode == XCB_PRESENT_COMPLETE_MODE_COPY ? "copy" : "other",
                           v->serial,v->msc,v->ust,now_ns());
                    if (fflush(stdout)) return 1;
                }
            }
            free(e);
        }
        if (xcb_connection_has_error(c)) return 1;
    }
    if (own) {
        eglMakeCurrent(s.egl,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
        eglDestroySurface(s.egl,s.surface); eglDestroyContext(s.egl,s.context);
        eglTerminate(s.egl); XDestroyWindow(s.x,s.win); XCloseDisplay(s.x);
    }
    xcb_disconnect(c);
    return 0;
}
