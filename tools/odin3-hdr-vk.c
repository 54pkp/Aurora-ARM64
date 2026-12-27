/* Aurora HDR Display Test. No shaders, assets, input grab or second color owner.
 * The WSI layer owns the Wayland color description for the Vulkan surface.
 * A successful queue present is not a display/scan-out measurement.
 */
#define _POSIX_C_SOURCE 200809L
#define VK_USE_PLATFORM_WAYLAND_KHR
#include <wayland-client.h>
#include "xdg-shell-client-protocol.h"
#include <vulkan/vulkan.h>
#include <errno.h>
#include <inttypes.h>
#include <limits.h>
#include <math.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define TITLE "Aurora HDR Display Test"
#define APP_ID "aurora-hdr-display-test"
#define HDR_LAYER "VK_LAYER_hdr_wsi"
#define COUNT(a) (sizeof(a) / sizeof((a)[0]))

static volatile sig_atomic_t quitting;
static void stop_signal(int sig) { (void)sig; quitting = 1; }
static void hard_stop(int sig)
{
    static const char msg[] = "deadline: driver/compositor did not return; exiting\n";
    (void)sig;
    ssize_t sent=write(STDERR_FILENO, msg, sizeof(msg) - 1);
    (void)sent;
    _exit(124);
}

static uint64_t now_ms(void)
{
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t) != 0) { perror("clock_gettime"); exit(1); }
    return (uint64_t)t.tv_sec * 1000 + (uint64_t)t.tv_nsec / 1000000;
}

static bool vk_ok(VkResult r, const char *step)
{
    if (r == VK_SUCCESS) return true;
    fprintf(stderr, "%s failed: VkResult=%d\n", step, (int)r);
    return false;
}
#define VK_OK(call) vk_ok((call), #call)

struct way {
    struct wl_display *display;
    struct wl_registry *registry;
    struct wl_compositor *compositor;
    struct wl_surface *surface;
    struct xdg_wm_base *wm;
    struct xdg_surface *xdg;
    struct xdg_toplevel *top;
    int pending_w, pending_h, w, h;
    bool configured, resize, closed;
};

static void global_add(void *data, struct wl_registry *reg, uint32_t name,
                       const char *iface, uint32_t ver)
{
    struct way *w = data;
    if (!w->compositor && !strcmp(iface, wl_compositor_interface.name))
        w->compositor = wl_registry_bind(reg, name, &wl_compositor_interface, ver < 4 ? ver : 4);
    else if (!w->wm && !strcmp(iface, xdg_wm_base_interface.name))
        w->wm = wl_registry_bind(reg, name, &xdg_wm_base_interface, 1);
}
static void global_remove(void *d, struct wl_registry *r, uint32_t n)
{ (void)d; (void)r; (void)n; }
static const struct wl_registry_listener reg_events = { .global=global_add, .global_remove=global_remove };

static void ping(void *d, struct xdg_wm_base *wm, uint32_t serial)
{ (void)d; xdg_wm_base_pong(wm, serial); }
static const struct xdg_wm_base_listener wm_events = { .ping=ping };

static void top_config(void *data, struct xdg_toplevel *top, int32_t width,
                       int32_t height, struct wl_array *states)
{
    struct way *w = data;
    (void)top; (void)states;
    w->pending_w = width > 0 ? width : (w->w > 0 ? w->w : 1920);
    w->pending_h = height > 0 ? height : (w->h > 0 ? w->h : 1080);
}
static void top_close(void *data, struct xdg_toplevel *top)
{ (void)top; ((struct way *)data)->closed = true; }
static const struct xdg_toplevel_listener top_events = { .configure=top_config, .close=top_close };

static void surface_config(void *data, struct xdg_surface *xdg, uint32_t serial)
{
    struct way *w = data;
    xdg_surface_ack_configure(xdg, serial);
    bool changed=!w->configured || w->w != w->pending_w || w->h != w->pending_h;
    if (changed) fprintf(stdout,"xdg configure: %dx%d (fullscreen requested)\n",w->pending_w,w->pending_h);
    w->resize |= changed;
    w->w = w->pending_w; w->h = w->pending_h; w->configured = true;
    xdg_surface_set_window_geometry(xdg, 0, 0, w->w, w->h);
    struct wl_region *opaque = wl_compositor_create_region(w->compositor);
    if (!opaque) { fprintf(stderr, "wl_region allocation failed\n"); w->closed = true; return; }
    wl_region_add(opaque, 0, 0, w->w, w->h);
    wl_surface_set_opaque_region(w->surface, opaque);
    wl_region_destroy(opaque);
}
static const struct xdg_surface_listener xdg_events = { .configure=surface_config };

/* Poll both the connection and client timer without blocking on a frame callback
 * when a QAM surface covers us. Mesa dispatches its WSI events on its own queue. */
static bool events(struct way *w, int timeout_ms)
{
    struct wl_display *d = w->display;
    while (wl_display_prepare_read(d) != 0)
        if (wl_display_dispatch_pending(d) < 0) return false;
    short interested = POLLIN;
    if (wl_display_flush(d) < 0) {
        if (errno != EAGAIN) { wl_display_cancel_read(d); return false; }
        interested |= POLLOUT;
    }
    struct pollfd p = { .fd=wl_display_get_fd(d), .events=interested };
    int rc = poll(&p, 1, timeout_ms);
    if (rc > 0 && (p.revents & POLLIN)) {
        if (wl_display_read_events(d) < 0) return false;
    } else {
        int saved = errno;
        wl_display_cancel_read(d);
        if (rc < 0 && saved != EINTR) return false;
    }
    if (rc > 0 && (p.revents & (POLLHUP | POLLERR | POLLNVAL))) return false;
    return wl_display_dispatch_pending(d) >= 0;
}

static bool open_way(struct way *w)
{
    w->pending_w=1920; w->pending_h=1080;
    if (!(w->display=wl_display_connect(NULL))) return false;
    if (!(w->registry=wl_display_get_registry(w->display))) return false;
    if (wl_registry_add_listener(w->registry, &reg_events, w) ||
        wl_display_roundtrip(w->display) < 0 || !w->compositor || !w->wm) return false;
    if (xdg_wm_base_add_listener(w->wm, &wm_events, w)) return false;
    if (!(w->surface=wl_compositor_create_surface(w->compositor))) return false;
    if (!(w->xdg=xdg_wm_base_get_xdg_surface(w->wm,w->surface))) return false;
    if (xdg_surface_add_listener(w->xdg,&xdg_events,w)) return false;
    if (!(w->top=xdg_surface_get_toplevel(w->xdg))) return false;
    if (xdg_toplevel_add_listener(w->top,&top_events,w)) return false;
    xdg_toplevel_set_title(w->top, TITLE);
    xdg_toplevel_set_app_id(w->top, APP_ID);
    xdg_toplevel_set_fullscreen(w->top,NULL);
    wl_surface_commit(w->surface); /* Initial empty commit; wait for configure before any WSI buffer. */
    return true;
}

struct choice { VkSurfaceFormatKHR sf; bool pq; };
struct frame { VkImageView view; VkFramebuffer fb; VkCommandBuffer cmd; VkSemaphore ready; };
struct chain {
    VkSwapchainKHR swap;
    VkRenderPass pass;
    VkExtent2D size;
    VkCommandPool pool;
    struct frame *frames;
    uint32_t count;
};
struct gpu {
    VkInstance inst;
    VkSurfaceKHR surf;
    VkPhysicalDevice phys;
    VkDevice dev;
    uint32_t family;
    VkQueue queue;
    VkSemaphore acquire;
    VkFence submitted;
    struct choice choice;
    bool colorspace;
    VkResult last_present;
};

static bool has_ext(const VkExtensionProperties *e, uint32_t n, const char *name)
{
    for (uint32_t i=0; i<n; ++i) if (!strcmp(e[i].extensionName,name)) return true;
    return false;
}
static bool inst_exts(const char *layer, VkExtensionProperties **ext, uint32_t *n)
{
    if (!VK_OK(vkEnumerateInstanceExtensionProperties(layer,n,NULL))) return false;
    if (!*n) return true;
    *ext=calloc(*n,sizeof(**ext));
    return *ext && VK_OK(vkEnumerateInstanceExtensionProperties(layer,n,*ext));
}
static bool instance(struct gpu *g, const struct way *w)
{
    VkExtensionProperties *global=NULL, *layer_ext=NULL;
    uint32_t ng=0, ne=0, nl=0;
    VkLayerProperties *layers=NULL;
    bool listed=false, ok=false;
    /* Match the pinned private manifest switches. Do not modify loader paths,
     * environment, other layers or activation policy for any other process. */
    const char *en=getenv("ENABLE_HDR_WSI"), *dis=getenv("DISABLE_HDR_WSI");
    bool opt_in=en && !strcmp(en,"1");
    bool disabled=dis && !strcmp(dis,"1");
    if (!VK_OK(vkEnumerateInstanceLayerProperties(&nl,NULL))) goto done;
    if (nl) {
        layers=calloc(nl,sizeof(*layers));
        if (!layers || !VK_OK(vkEnumerateInstanceLayerProperties(&nl,layers))) goto done;
        for (uint32_t i=0;i<nl;++i)
            if (!strcmp(layers[i].layerName,HDR_LAYER)) listed=true;
    }
    bool request=listed && opt_in && !disabled;
    if (!inst_exts(NULL,&global,&ng) || (request && !inst_exts(HDR_LAYER,&layer_ext,&ne))) goto done;
    const char *ext[] = {VK_KHR_SURFACE_EXTENSION_NAME, VK_KHR_WAYLAND_SURFACE_EXTENSION_NAME,
                         VK_EXT_SWAPCHAIN_COLOR_SPACE_EXTENSION_NAME};
    for (size_t i=0;i<COUNT(ext);++i) {
        bool found=has_ext(global,ng,ext[i]) || has_ext(layer_ext,ne,ext[i]);
        if (i==2) g->colorspace=found;
        else if (!found) { fprintf(stderr,"required extension missing: %s\n",ext[i]); goto done; }
    }
    const char *name=HDR_LAYER;
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.pApplicationName=TITLE,
        .apiVersion=VK_API_VERSION_1_0};
    VkInstanceCreateInfo ci={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&app,
        .enabledLayerCount=request?1u:0u,.ppEnabledLayerNames=request?&name:NULL,
        .enabledExtensionCount=g->colorspace?3u:2u,.ppEnabledExtensionNames=ext};
    if (!VK_OK(vkCreateInstance(&ci,NULL,&g->inst))) goto done;
    fprintf(stdout,"instance: %s enumerated=%d private_enable_1=%d private_disable_1=%d"
            " explicit_request=%d; %s %s enabled; %s=%s\n",HDR_LAYER,listed,opt_in,disabled,request,
            ext[0],ext[1],ext[2],g->colorspace?"enabled":"not available");
    VkWaylandSurfaceCreateInfoKHR wi={.sType=VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR,
        .display=w->display,.surface=w->surface};
    ok=VK_OK(vkCreateWaylandSurfaceKHR(g->inst,&wi,NULL,&g->surf));
done:
    free(layers); free(layer_ext); free(global); return ok;
}

/* Odin3's direct path is AR30/XR30; never substitute channel-swapped,
 * floating-point or VK_FORMAT_UNDEFINED advertisements for this exact pair. */
static const VkFormat pq_formats[]={VK_FORMAT_A2R10G10B10_UNORM_PACK32};
static const VkFormat sdr_formats[]={VK_FORMAT_B8G8R8A8_SRGB,VK_FORMAT_R8G8B8A8_SRGB,
    VK_FORMAT_B8G8R8A8_UNORM,VK_FORMAT_R8G8B8A8_UNORM};
static const char *fmt_name(VkFormat f)
{
    switch(f) {
    case VK_FORMAT_A2R10G10B10_UNORM_PACK32: return "A2R10G10B10_UNORM_PACK32";
    case VK_FORMAT_B8G8R8A8_SRGB: return "B8G8R8A8_SRGB";
    case VK_FORMAT_R8G8B8A8_SRGB: return "R8G8B8A8_SRGB";
    case VK_FORMAT_B8G8R8A8_UNORM: return "B8G8R8A8_UNORM";
    case VK_FORMAT_R8G8B8A8_UNORM: return "R8G8B8A8_UNORM";
    default: return "unsupported";
    }
}
static bool pick_format(VkPhysicalDevice pd, const VkSurfaceFormatKHR *sf, uint32_t n,
                        bool pq, struct choice *out)
{
    const VkFormat *formats=pq?pq_formats:sdr_formats;
    size_t count=pq?COUNT(pq_formats):COUNT(sdr_formats);
    VkColorSpaceKHR cs=pq?VK_COLOR_SPACE_HDR10_ST2084_EXT:VK_COLOR_SPACE_SRGB_NONLINEAR_KHR;
    for (size_t f=0;f<count;++f) {
        VkFormatProperties prop;
        vkGetPhysicalDeviceFormatProperties(pd,formats[f],&prop);
        if (!(prop.optimalTilingFeatures & VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT)) continue;
        for (uint32_t i=0;i<n;++i) {
            if (sf[i].colorSpace!=cs) continue;
            if (sf[i].format!=formats[f]) continue; /* Require an actual enumerated pair. */
            *out=(struct choice){.sf={.format=formats[f],.colorSpace=cs},.pq=pq};
            return true;
        }
    }
    return false;
}

struct candidate { VkPhysicalDevice pd; uint32_t family; struct choice fmt; };
static bool candidates(struct gpu *g, VkPhysicalDevice pd, struct candidate *hdr,
                       struct candidate *sdr, bool *pq_seen)
{
    uint32_t ne=0,nq=0,nf=0;
    VkExtensionProperties *ex=NULL;
    VkQueueFamilyProperties *qp=NULL;
    VkSurfaceFormatKHR *sf=NULL;
    bool ok=false;
    if (!VK_OK(vkEnumerateDeviceExtensionProperties(pd,NULL,&ne,NULL))) goto out;
    if (ne) {
        ex=calloc(ne,sizeof(*ex));
        if (!ex || !VK_OK(vkEnumerateDeviceExtensionProperties(pd,NULL,&ne,ex))) goto out;
    }
    if (!has_ext(ex,ne,VK_KHR_SWAPCHAIN_EXTENSION_NAME)) { ok=true; goto out; }
    vkGetPhysicalDeviceQueueFamilyProperties(pd,&nq,NULL);
    if (!nq) { ok=true; goto out; }
    qp=calloc(nq,sizeof(*qp)); if (!qp) goto out;
    vkGetPhysicalDeviceQueueFamilyProperties(pd,&nq,qp);
    uint32_t q=0;
    for (;q<nq;++q) {
        if (!(qp[q].queueFlags & VK_QUEUE_GRAPHICS_BIT) || !qp[q].queueCount) continue;
        VkBool32 present=VK_FALSE;
        if (!VK_OK(vkGetPhysicalDeviceSurfaceSupportKHR(pd,q,g->surf,&present))) goto out;
        if (present) break;
    }
    if (q==nq) { ok=true; goto out; }
    if (!VK_OK(vkGetPhysicalDeviceSurfaceFormatsKHR(pd,g->surf,&nf,NULL))) goto out;
    if (!nf) { ok=true; goto out; }
    sf=calloc(nf,sizeof(*sf)); if (!sf) goto out;
    if (!VK_OK(vkGetPhysicalDeviceSurfaceFormatsKHR(pd,g->surf,&nf,sf))) goto out;
    bool advertised=false;
    for (uint32_t i=0;i<nf;++i) if (sf[i].colorSpace==VK_COLOR_SPACE_HDR10_ST2084_EXT) advertised=true;
    *pq_seen |= advertised;
    VkSurfaceCapabilitiesKHR caps;
    if (!VK_OK(vkGetPhysicalDeviceSurfaceCapabilitiesKHR(pd,g->surf,&caps))) goto out;
    if (!(caps.supportedUsageFlags & VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT)) { ok=true; goto out; }
    struct choice picked;
    if (g->colorspace && !hdr->pd && pick_format(pd,sf,nf,true,&picked))
        *hdr=(struct candidate){pd,q,picked};
    if (!sdr->pd && pick_format(pd,sf,nf,false,&picked)) *sdr=(struct candidate){pd,q,picked};
    ok=true;
out:
    free(sf); free(qp); free(ex); return ok;
}

static bool device(struct gpu *g)
{
    uint32_t n=0;
    if (!VK_OK(vkEnumeratePhysicalDevices(g->inst,&n,NULL)) || !n) return false;
    VkPhysicalDevice *list=calloc(n,sizeof(*list)); if (!list) return false;
    struct candidate hdr={0}, sdr={0};
    bool seen=false, ok=VK_OK(vkEnumeratePhysicalDevices(g->inst,&n,list));
    for (uint32_t i=0;ok && i<n;++i) ok=candidates(g,list[i],&hdr,&sdr,&seen);
    free(list); if (!ok) return false;
    if (seen && !hdr.pd)
        fprintf(stderr,"PQ advertised but no usable enumerated AR30/PQ pair; seeking explicit SDR fallback\n");
    struct candidate c=hdr.pd?hdr:sdr;
    if (!c.pd) { fprintf(stderr,"no supported Wayland swapchain format\n"); return false; }
    g->phys=c.pd; g->family=c.family; g->choice=c.fmt;
    float priority=1.0f;
    VkDeviceQueueCreateInfo queue={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=c.family,.queueCount=1,.pQueuePriorities=&priority};
    const char *ext=VK_KHR_SWAPCHAIN_EXTENSION_NAME;
    VkDeviceCreateInfo info={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.queueCreateInfoCount=1,
        .pQueueCreateInfos=&queue,.enabledExtensionCount=1,.ppEnabledExtensionNames=&ext};
    if (!VK_OK(vkCreateDevice(c.pd,&info,NULL,&g->dev))) return false;
    vkGetDeviceQueue(g->dev,c.family,0,&g->queue);
    VkPhysicalDeviceProperties props;
    vkGetPhysicalDeviceProperties(c.pd,&props);
    fprintf(stdout,"device=%s queue=%u %s enabled selected_pair=%s\n",props.deviceName,c.family,ext,
            c.fmt.pq?"HDR10/ST2084/BT.2020":"SDR FALLBACK: no eligible AR30/PQ surface pair");
    VkSemaphoreCreateInfo sem={.sType=VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
    VkFenceCreateInfo fence={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,.flags=VK_FENCE_CREATE_SIGNALED_BIT};
    return VK_OK(vkCreateSemaphore(g->dev,&sem,NULL,&g->acquire)) &&
           VK_OK(vkCreateFence(g->dev,&fence,NULL,&g->submitted));
}

/* Absolute ST 2084 inverse EOTF. Limit the highest stored code to the
 * representable value at or immediately below 650 cd/m2, even after rounding. */
static double pq_code(double nits)
{
    const double m1=2610.0/16384.0, m2=2523.0/32.0, c1=3424.0/4096.0;
    const double c2=2413.0/128.0, c3=2392.0/128.0;
    double y=pow(nits/10000.0,m1);
    return pow((c1+c2*y)/(1.0+c3*y),m2);
}
static float channel(struct choice f,double nits)
{
    nits=fmax(0.0,fmin(650.0,nits));
    if (f.pq) {
        return (float)fmin(pq_code(nits),floor(pq_code(650.0)*1023.0)/1023.0);
    }
    /* SDR is a normalized preview: 650 source nits maps to display white.
     * sRGB attachment clears do linear->sRGB; plain UNORM needs encoded values. */
    double linear=nits/650.0;
    if (f.sf.format==VK_FORMAT_B8G8R8A8_SRGB || f.sf.format==VK_FORMAT_R8G8B8A8_SRGB)
        return (float)linear;
    return (float)(linear<=0.0031308?12.92*linear:1.055*pow(linear,1.0/2.4)-0.055);
}
static VkClearValue ink(struct choice f,double r,double g,double b)
{
    return (VkClearValue){.color.float32={channel(f,r),channel(f,g),channel(f,b),1.0f}};
}

struct pen { VkCommandBuffer cmd; double scale,ox,oy; int w,h; };
static bool to_rect(const struct pen *p,int x,int y,int w,int h,VkClearRect *rect)
{
    int l=(int)lround(p->ox+x*p->scale), t=(int)lround(p->oy+y*p->scale);
    int r=(int)lround(p->ox+(x+w)*p->scale), b=(int)lround(p->oy+(y+h)*p->scale);
    l=l<0?0:l; t=t<0?0:t; r=r>p->w?p->w:r; b=b>p->h?p->h:b;
    if (r<=l || b<=t) return false;
    *rect=(VkClearRect){.rect={.offset={l,t},.extent={(uint32_t)(r-l),(uint32_t)(b-t)}},
                        .baseArrayLayer=0,.layerCount=1};
    return true;
}
static void fill(const struct pen *p,VkClearValue color,const VkClearRect *rs,uint32_t n)
{
    if (!n) return;
    VkClearAttachment att={.aspectMask=VK_IMAGE_ASPECT_COLOR_BIT,.colorAttachment=0,.clearValue=color};
    vkCmdClearAttachments(p->cmd,1,&att,n,rs);
}
static void box(const struct pen *p,int x,int y,int w,int h,VkClearValue color)
{
    VkClearRect r;
    if (to_rect(p,x,y,w,h,&r)) fill(p,color,&r,1);
}

/* A deliberately small self-contained five-column square display face. */
static const uint8_t font[][7]={
    {14,17,19,21,25,17,14},{4,12,4,4,4,4,14},{14,17,1,2,4,8,31},
    {30,1,1,14,1,1,30},{2,6,10,18,31,2,2},{31,16,16,30,1,1,30},
    {14,16,16,30,17,17,14},{31,1,2,4,8,8,8},{14,17,17,14,17,17,14},
    {14,17,17,15,1,1,14},
    {14,17,17,31,17,17,17},{30,17,17,30,17,17,30},{15,16,16,16,16,16,15},
    {30,17,17,17,17,17,30},{31,16,16,30,16,16,31},{31,16,16,30,16,16,16},
    {15,16,16,23,17,17,15},{17,17,17,31,17,17,17},{14,4,4,4,4,4,14},
    {7,2,2,2,2,18,12},{17,18,20,24,20,18,17},{16,16,16,16,16,16,31},
    {17,27,21,21,17,17,17},{17,25,25,21,19,19,17},{14,17,17,17,17,17,14},
    {30,17,17,30,16,16,16},{14,17,17,17,21,18,13},{30,17,17,30,20,18,17},
    {15,16,16,14,1,1,30},{31,4,4,4,4,4,4},{17,17,17,17,17,17,14},
    {17,17,17,17,17,10,4},{17,17,17,21,21,27,17},{17,17,10,4,10,17,17},
    {17,17,10,4,4,4,4},{31,1,2,4,8,16,31},{1,1,2,4,8,16,16},
    {0,0,0,31,0,0,0},{0,0,0,0,0,6,6}
};
static int glyph(char c)
{
    if (c>='0' && c<='9') return c-'0';
    if (c>='A' && c<='Z') return 10+c-'A';
    return c=='/'?36:c=='-'?37:c=='.'?38:-1;
}
static void label(const struct pen *p,int x,int y,int size,const char *s,VkClearValue color)
{
    VkClearRect batch[64];
    uint32_t n=0;
    for (;*s;++s,x+=6*size) {
        int ch=glyph(*s); if (ch<0) continue;
        for (int row=0;row<7;++row) {
            unsigned bits=font[ch][row];
            for (int col=0;col<5;) {
                if (!(bits & (16u>>col))) { ++col; continue; }
                int start=col++;
                while (col<5 && (bits & (16u>>col))) ++col;
                if (to_rect(p,x+start*size,y+row*size,(col-start)*size,size,&batch[n])) ++n;
                if (n==COUNT(batch)) { fill(p,color,batch,n); n=0; }
            }
        }
    }
    fill(p,color,batch,n);
}

static void chart(VkCommandBuffer cmd,VkExtent2D extent,struct choice f)
{
    struct pen p={.cmd=cmd,.w=(int)extent.width,.h=(int)extent.height};
    p.scale=fmin(p.w/1920.0,p.h/1080.0);
    p.ox=(p.w-1920*p.scale)/2.0; p.oy=(p.h-1080*p.scale)/2.0;
    VkClearValue panel=ink(f,3,5,8), line=ink(f,9,15,21), paper=ink(f,135,150,160);
    VkClearValue quiet=ink(f,42,60,72), accent=ink(f,12,110,103);
    box(&p,92,73,38,8,accent);
    label(&p,149,66,3,"AURORA / DISPLAY LAB",paper);
    label(&p,1500,66,3,"ODIN3 / NATIVE",quiet);
    box(&p,92,112,1736,2,line);
    label(&p,92,158,9,f.pq?"HDR10 DISPLAY TEST":"SDR FALLBACK",paper);
    label(&p,95,252,3,f.pq?"ST 2084 / BT.2020 / ABSOLUTE LUMINANCE":
                           "NO AR30 PQ PAIR / RELATIVE SDR PREVIEW",accent);
    label(&p,95,335,3,f.pq?"01 / REFERENCE WINDOWS - NITS":"01 / SOURCE NITS - SCALED TO SDR",quiet);
    static const int levels[]={100,203,400,650};
    static const char *const values[]={"100","203","400","650"};
    for (int i=0;i<4;++i) {
        int x=92+440*i, lum=levels[i];
        box(&p,x,390,416,220,panel);
        box(&p,x,390,416,2,line);
        box(&p,x+27,431,130,82,ink(f,lum,lum,lum));
        label(&p,x+29,554,5,values[i],paper);
        label(&p,x+137,568,3,"NITS",quiet);
        box(&p,x+372,558,15,3,accent);
    }
    label(&p,95,682,3,f.pq?"02 / BT.2020 PRIMARY AND SECONDARY PATCHES":
                           "02 / SRGB PRIMARY AND SECONDARY PREVIEW",quiet);
    static const unsigned rgb[]={4,2,1,6,3,5};
    static const char *const names[]={"RED","GREEN","BLUE","YELLOW","CYAN","MAGENTA"};
    for (int i=0;i<6;++i) {
        int x=92+i*293; unsigned v=rgb[i];
        box(&p,x,736,271,120,panel);
        box(&p,x+18,751,235,49,ink(f,(v&4)?100:0,(v&2)?100:0,(v&1)?100:0));
        label(&p,x+18,822,3,names[i],paper);
    }
    label(&p,95,914,2,f.pq?"03 / NEAR BLACK TO 100 NITS":"03 / RELATIVE SDR RAMP",quiet);
    for (int i=0;i<64;++i) {
        double t=i/63.0, lum=100*t*t;
        box(&p,92+i*27,944,27,22,ink(f,lum,lum,lum));
    }
    box(&p,92,1001,1736,2,line);
    label(&p,95,1028,2,"WAYLAND / VULKAN",quiet);
    label(&p,1362,1028,2,"STATIC PATTERN / NO INPUT GRAB",quiet);
}

static bool record(struct chain *c,struct frame *f,struct choice fmt)
{
    VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    if (!VK_OK(vkBeginCommandBuffer(f->cmd,&begin))) return false;
    VkClearValue background=ink(fmt,0.8,1.4,2.4);
    VkRenderPassBeginInfo pass={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
        .renderPass=c->pass,.framebuffer=f->fb,.renderArea={.extent=c->size},
        .clearValueCount=1,.pClearValues=&background};
    vkCmdBeginRenderPass(f->cmd,&pass,VK_SUBPASS_CONTENTS_INLINE);
    chart(f->cmd,c->size,fmt);
    vkCmdEndRenderPass(f->cmd);
    return VK_OK(vkEndCommandBuffer(f->cmd));
}

static void drop_chain(VkDevice d,struct chain *c)
{
    /* Caller has waited for prior submissions/presentation on recreation. */
    if (c->pool) vkDestroyCommandPool(d,c->pool,NULL);
    for (uint32_t i=0;c->frames && i<c->count;++i) {
        struct frame *f=&c->frames[i];
        if (f->fb) vkDestroyFramebuffer(d,f->fb,NULL);
        if (f->view) vkDestroyImageView(d,f->view,NULL);
        if (f->ready) vkDestroySemaphore(d,f->ready,NULL);
    }
    if (c->pass) vkDestroyRenderPass(d,c->pass,NULL);
    if (c->swap) vkDestroySwapchainKHR(d,c->swap,NULL);
    free(c->frames); *c=(struct chain){0};
}

static bool make_frame(struct gpu *g,struct chain *c,struct frame *f,VkImage image)
{
    VkImageViewCreateInfo vi={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        .image=image,.viewType=VK_IMAGE_VIEW_TYPE_2D,.format=g->choice.sf.format,
        .subresourceRange={.aspectMask=VK_IMAGE_ASPECT_COLOR_BIT,.levelCount=1,.layerCount=1}};
    if (!VK_OK(vkCreateImageView(g->dev,&vi,NULL,&f->view))) return false;
    VkFramebufferCreateInfo fb={.sType=VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
        .renderPass=c->pass,.attachmentCount=1,.pAttachments=&f->view,
        .width=c->size.width,.height=c->size.height,.layers=1};
    if (!VK_OK(vkCreateFramebuffer(g->dev,&fb,NULL,&f->fb))) return false;
    VkCommandBufferAllocateInfo alloc={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool=c->pool,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VkSemaphoreCreateInfo si={.sType=VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
    return VK_OK(vkAllocateCommandBuffers(g->dev,&alloc,&f->cmd)) &&
           VK_OK(vkCreateSemaphore(g->dev,&si,NULL,&f->ready)) && record(c,f,g->choice);
}

static bool refresh_format(struct gpu *g)
{
    uint32_t n=0;
    if (!VK_OK(vkGetPhysicalDeviceSurfaceFormatsKHR(g->phys,g->surf,&n,NULL)) || !n) return false;
    VkSurfaceFormatKHR *sf=calloc(n,sizeof(*sf));
    if (!sf) return false;
    bool ok=VK_OK(vkGetPhysicalDeviceSurfaceFormatsKHR(g->phys,g->surf,&n,sf));
    if (ok) {
        bool pq=g->colorspace && pick_format(g->phys,sf,n,true,&g->choice);
        ok=pq || pick_format(g->phys,sf,n,false,&g->choice);
        if (!ok) fprintf(stderr,"no eligible AR30/PQ pair or explicit SDR format on current surface\n");
    }
    free(sf); return ok;
}
static uint32_t between(uint32_t v,uint32_t low,uint32_t high)
{ return v<low?low:(v>high?high:v); }

enum rebuild { BUILD_FAIL, BUILD_LATER, BUILD_OK };
static enum rebuild build(struct gpu *g,struct way *w,struct chain *c)
{
    VkSurfaceCapabilitiesKHR caps;
    if (!refresh_format(g) || !VK_OK(vkGetPhysicalDeviceSurfaceCapabilitiesKHR(g->phys,g->surf,&caps)))
        return BUILD_FAIL;
    if (!(caps.supportedUsageFlags & VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT)) return BUILD_FAIL;
    VkExtent2D size=caps.currentExtent;
    if (size.width==UINT32_MAX) {
        size.width=between((uint32_t)w->w,caps.minImageExtent.width,caps.maxImageExtent.width);
        size.height=between((uint32_t)w->h,caps.minImageExtent.height,caps.maxImageExtent.height);
    }
    if (!size.width || !size.height) return BUILD_LATER;
    if (size.width>INT_MAX || size.height>INT_MAX) return BUILD_FAIL;
    if (!VK_OK(vkDeviceWaitIdle(g->dev))) return BUILD_FAIL;
    struct chain next={.size=size};
    uint32_t images=caps.minImageCount+1;
    if (caps.maxImageCount && images>caps.maxImageCount) images=caps.maxImageCount;
    VkCompositeAlphaFlagBitsKHR alpha=VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR;
    if (!(caps.supportedCompositeAlpha & alpha)) {
        if (caps.supportedCompositeAlpha & VK_COMPOSITE_ALPHA_PRE_MULTIPLIED_BIT_KHR)
            alpha=VK_COMPOSITE_ALPHA_PRE_MULTIPLIED_BIT_KHR;
        else if (caps.supportedCompositeAlpha & VK_COMPOSITE_ALPHA_POST_MULTIPLIED_BIT_KHR)
            alpha=VK_COMPOSITE_ALPHA_POST_MULTIPLIED_BIT_KHR;
        else if (caps.supportedCompositeAlpha & VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR)
            alpha=VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR;
        else return BUILD_FAIL;
    }
    /* Release the retired WSI object before asking the HDR layer for another
     * swapchain on this wl_surface; do not overlap two color-surface owners. */
    drop_chain(g->dev,c);
    VkSwapchainCreateInfoKHR sc={.sType=VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
        .surface=g->surf,.minImageCount=images,.imageFormat=g->choice.sf.format,
        .imageColorSpace=g->choice.sf.colorSpace,.imageExtent=size,.imageArrayLayers=1,
        .imageUsage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,.imageSharingMode=VK_SHARING_MODE_EXCLUSIVE,
        .preTransform=caps.currentTransform,.compositeAlpha=alpha,.presentMode=VK_PRESENT_MODE_FIFO_KHR,
        .clipped=VK_TRUE,.oldSwapchain=VK_NULL_HANDLE};
    VkResult result=vkCreateSwapchainKHR(g->dev,&sc,NULL,&next.swap);
    if (result==VK_ERROR_OUT_OF_DATE_KHR) return BUILD_LATER;
    if (!vk_ok(result,"vkCreateSwapchainKHR")) return BUILD_FAIL;
    VkImage *handles=NULL;
    VkAttachmentDescription attachment={.format=sc.imageFormat,.samples=VK_SAMPLE_COUNT_1_BIT,
        .loadOp=VK_ATTACHMENT_LOAD_OP_CLEAR,.storeOp=VK_ATTACHMENT_STORE_OP_STORE,
        .stencilLoadOp=VK_ATTACHMENT_LOAD_OP_DONT_CARE,.stencilStoreOp=VK_ATTACHMENT_STORE_OP_DONT_CARE,
        .initialLayout=VK_IMAGE_LAYOUT_UNDEFINED,.finalLayout=VK_IMAGE_LAYOUT_PRESENT_SRC_KHR};
    VkAttachmentReference ref={.attachment=0,.layout=VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
    VkSubpassDescription sub={.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS,.colorAttachmentCount=1,
        .pColorAttachments=&ref};
    VkSubpassDependency dep={.srcSubpass=VK_SUBPASS_EXTERNAL,.dstSubpass=0,
        .srcStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,.dstStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
        .dstAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT};
    VkRenderPassCreateInfo pass={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
        .attachmentCount=1,.pAttachments=&attachment,.subpassCount=1,.pSubpasses=&sub,
        .dependencyCount=1,.pDependencies=&dep};
    VkCommandPoolCreateInfo pool={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,.queueFamilyIndex=g->family};
    if (!VK_OK(vkCreateRenderPass(g->dev,&pass,NULL,&next.pass)) ||
        !VK_OK(vkCreateCommandPool(g->dev,&pool,NULL,&next.pool)) ||
        !VK_OK(vkGetSwapchainImagesKHR(g->dev,next.swap,&next.count,NULL)) || !next.count) goto fail;
    next.frames=calloc(next.count,sizeof(*next.frames));
    handles=calloc(next.count,sizeof(*handles));
    if (!next.frames || !handles || !VK_OK(vkGetSwapchainImagesKHR(g->dev,next.swap,&next.count,handles)))
        goto fail;
    for (uint32_t i=0;i<next.count;++i)
        if (!make_frame(g,&next,&next.frames[i],handles[i])) goto fail;
    free(handles); *c=next; w->resize=false;
    fprintf(stdout,"vkCreateSwapchainKHR=VK_SUCCESS %ux%u images=%u format=%s(%d) colorspace=%s(%d) fifo mode=%s\n",
            size.width,size.height,c->count,fmt_name(sc.imageFormat),(int)sc.imageFormat,
            g->choice.pq?"HDR10_ST2084_EXT":"SRGB_NONLINEAR_KHR",(int)sc.imageColorSpace,
            g->choice.pq?"PQ":"SDR_FALLBACK_NO_ELIGIBLE_AR30_PQ");
    return BUILD_OK;
fail:
    free(handles); drop_chain(g->dev,&next); return BUILD_FAIL;
}

enum presentation { DRAW_FAIL, DRAW_WAIT, DRAW_REBUILD, DRAW_PRESENT, DRAW_SUBOPTIMAL };
static enum presentation present(struct gpu *g,struct chain *c)
{
    /* Reuse acquire semaphore only after its queue wait has finished; the
     * render-finished semaphore is indexed by the reacquired swapchain image. */
    VkResult r=vkGetFenceStatus(g->dev,g->submitted);
    if (r==VK_NOT_READY) return DRAW_WAIT;
    if (!vk_ok(r,"vkGetFenceStatus")) return DRAW_FAIL;
    uint32_t i=0;
    r=vkAcquireNextImageKHR(g->dev,c->swap,0,g->acquire,VK_NULL_HANDLE,&i);
    if (r==VK_TIMEOUT || r==VK_NOT_READY) return DRAW_WAIT;
    if (r==VK_ERROR_OUT_OF_DATE_KHR) return DRAW_REBUILD;
    bool sub=r==VK_SUBOPTIMAL_KHR;
    if (!sub && !vk_ok(r,"vkAcquireNextImageKHR")) return DRAW_FAIL;
    if (i>=c->count) return DRAW_FAIL;
    struct frame *f=&c->frames[i];
    const VkPipelineStageFlags stage=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;
    VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.waitSemaphoreCount=1,.pWaitSemaphores=&g->acquire,
        .pWaitDstStageMask=&stage,.commandBufferCount=1,.pCommandBuffers=&f->cmd,.signalSemaphoreCount=1,
        .pSignalSemaphores=&f->ready};
    if (!VK_OK(vkResetFences(g->dev,1,&g->submitted)) ||
        !VK_OK(vkQueueSubmit(g->queue,1,&submit,g->submitted))) return DRAW_FAIL;
    VkPresentInfoKHR pi={.sType=VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,.waitSemaphoreCount=1,
        .pWaitSemaphores=&f->ready,.swapchainCount=1,.pSwapchains=&c->swap,.pImageIndices=&i};
    r=vkQueuePresentKHR(g->queue,&pi);
    g->last_present=r;
    if (r==VK_ERROR_OUT_OF_DATE_KHR) return DRAW_REBUILD;
    if (r!=VK_SUBOPTIMAL_KHR && !vk_ok(r,"vkQueuePresentKHR")) return DRAW_FAIL;
    return (r==VK_SUBOPTIMAL_KHR || sub)?DRAW_SUBOPTIMAL:DRAW_PRESENT;
}

int main(void)
{
    (void)setvbuf(stdout,NULL,_IOLBF,0);
    struct sigaction act={.sa_handler=hard_stop};
    sigemptyset(&act.sa_mask);
    if (sigaction(SIGALRM,&act,NULL)<0) { perror("SIGALRM"); return 1; }
    alarm(180); /* Includes connect, any blocked driver call, idle and teardown. */
    uint64_t start=now_ms(), finish=start+175000, next_frame=0, built=0, frames=0;
    act.sa_handler=stop_signal;
    if (sigaction(SIGINT,&act,NULL)<0 || sigaction(SIGTERM,&act,NULL)<0) { perror("signals"); return 1; }
    struct way w={0}; struct gpu g={0}; struct chain c={0};
    bool failed=false;
    if (!open_way(&w)) { fprintf(stderr,"Wayland/xdg_toplevel initialization failed\n"); failed=true; goto out; }
    while (!w.configured && !w.closed && !quitting && now_ms()<finish)
        if (!events(&w,50)) { fprintf(stderr,"Wayland initial configure failed\n"); failed=true; goto out; }
    if (w.closed || quitting || !w.configured) goto out;
    if (!instance(&g,&w) || !device(&g)) { fprintf(stderr,"Vulkan initialization failed\n"); failed=true; goto out; }
    while (!quitting && !w.closed && now_ms()<finish) {
        uint64_t t=now_ms();
        int delay=t<next_frame?(int)(next_frame-t):0;
        if (!events(&w,delay>24?24:delay)) { fprintf(stderr,"Wayland disconnected\n"); failed=true; break; }
        if (quitting || w.closed) break;
        t=now_ms(); if (t<next_frame) continue;
        if (w.resize || !c.swap) {
            enum rebuild b=build(&g,&w,&c);
            if (b==BUILD_FAIL) { fprintf(stderr,"swapchain setup failed\n"); failed=true; break; }
            if (b==BUILD_LATER) { next_frame=t+24; continue; }
            built=now_ms();
        }
        enum presentation result=present(&g,&c);
        if (result==DRAW_FAIL) { failed=true; break; }
        if (result==DRAW_REBUILD) w.resize=true;
        if (result==DRAW_PRESENT || result==DRAW_SUBOPTIMAL) {
            ++frames;
            if (frames==1 || frames%300==0)
                fprintf(stdout,"queue_present_accepted=%" PRIu64 " vkQueuePresentKHR=%d elapsed_ms=%" PRIu64
                        " path=%s\n",frames,(int)g.last_present,now_ms()-start,g.choice.pq?"AR30_HDR10_PQ":"SDR");
            if (result==DRAW_SUBOPTIMAL && now_ms()-built>=2000) w.resize=true;
        }
        next_frame=now_ms()+(result==DRAW_WAIT || result==DRAW_REBUILD?8u:33u);
    }
out:
    if (g.dev) {
        if (!VK_OK(vkDeviceWaitIdle(g.dev))) failed=true;
        drop_chain(g.dev,&c);
        if (g.submitted) vkDestroyFence(g.dev,g.submitted,NULL);
        if (g.acquire) vkDestroySemaphore(g.dev,g.acquire,NULL);
        vkDestroyDevice(g.dev,NULL);
    }
    if (g.surf) vkDestroySurfaceKHR(g.inst,g.surf,NULL);
    if (g.inst) vkDestroyInstance(g.inst,NULL);
    if (w.top) xdg_toplevel_destroy(w.top);
    if (w.xdg) xdg_surface_destroy(w.xdg);
    if (w.surface) wl_surface_destroy(w.surface);
    if (w.wm) xdg_wm_base_destroy(w.wm);
    if (w.compositor) wl_compositor_destroy(w.compositor);
    if (w.registry) wl_registry_destroy(w.registry);
    if (w.display) wl_display_disconnect(w.display);
    fprintf(stdout,"exit=%s queue_present_accepted=%" PRIu64 " elapsed_ms=%" PRIu64
            " (WSI acceptance, not physical HDR evidence)\n",
            failed?"error":(w.closed?"closed":(quitting?"signal":"timeout")),frames,now_ms()-start);
    return failed || !frames?1:0;
}
