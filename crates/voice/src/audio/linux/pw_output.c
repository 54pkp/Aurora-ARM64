/* SPDX-License-Identifier: MIT
 * Minimal, header-compiled PipeWire output adapter. All operations on one
 * non-RT loop thread. No source, monitor node, capture, file or PCM logging.
 * Only opaque pointers and our own fixed-width clock record cross into Rust.
 */
#include <pipewire/pipewire.h>
#include <pipewire/keys.h>
#include <pipewire/link.h>
#include <errno.h>
#include <spa/param/audio/format-utils.h>
#include <spa/param/buffers.h>
#include <spa/pod/builder.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <limits.h>

#define AURORA_RATE 48000u
#define AURORA_STRIDE 4u
#define AURORA_PREFERRED_FRAMES 960u
#define AURORA_MAX_FRAMES (16384u / AURORA_STRIDE)
#define AURORA_MAX_LINKS 8u

struct aurora_pw_clock {
    uint64_t observed_ns;
    int64_t report_ns;
    uint64_t ticks;
    int64_t delay;
    uint64_t queued, buffered;
    uint32_t rate_num, rate_denom;
};
struct aurora_pw;
struct owned_link {
    struct aurora_pw *owner;
    struct pw_link *proxy;
    struct spa_hook listener;
    uint32_t id, output_port, input_port;
    int seen, active;
};
struct aurora_pw {
    struct pw_main_loop *loop;
    struct pw_context *context;
    struct pw_core *core;
    struct pw_stream *stream;
    struct pw_registry *registry;
    struct spa_hook registry_listener;
    struct owned_link links[AURORA_MAX_LINKS];
    uint32_t own_node, target_node, link_count;
    int registry_seq, registry_done, route_ready;
    struct spa_hook core_listener, stream_listener;
    struct pw_buffer *pending;
    uint32_t pending_frames;
    uint32_t cookie;
    int format_ok, streaming, ever_streaming, ready, fault, entered;
};

static void core_info(void *data, const struct pw_core_info *info) {
    struct aurora_pw *s=data;
    if (!info || info->cookie==0 || (s->cookie!=0 && info->cookie!=s->cookie)) {
        s->fault=1;
        return;
    }
    s->cookie=info->cookie;
}
static void core_done(void *data, uint32_t id, int seq) {
    struct aurora_pw *s=data;
    if (id==PW_ID_CORE && s->registry && seq==s->registry_seq) s->registry_done=1;
}
static void core_error(void *data, uint32_t id, int seq, int res, const char *message) {
    (void)id;(void)seq;(void)res;(void)message;
    ((struct aurora_pw *)data)->fault=1;
}
static const struct pw_core_events core_events={
    .version=PW_VERSION_CORE_EVENTS,.info=core_info,.done=core_done,.error=core_error
};
/* Listen only to the links whose output node is our own stream. Do not
 * bind other clients/nodes, inspect other streams, or subscribe to audio. */
static int prop_id(const struct spa_dict *props,const char *key,uint32_t *out) {
    const char *text=props ? spa_dict_lookup(props,key) : NULL;
    if (!text || !*text) return 0;
    for (const char *p=text;*p;p++) if (*p<'0'||*p>'9') return 0;
    errno=0;
    char *end=NULL;
    unsigned long n=strtoul(text,&end,10);
    if (errno || !end || *end || n==0 || n>=PW_ID_ANY) return 0;
    *out=(uint32_t)n;
    return 1;
}
static void owned_link_info(void *data,const struct pw_link_info *info) {
    struct owned_link *link=data;
    struct aurora_pw *s=link->owner;
    if (!info || info->id!=link->id || info->output_node_id!=s->own_node ||
        info->input_node_id!=s->target_node || !info->output_port_id ||
        !info->input_port_id || info->state<PW_LINK_STATE_INIT ||
        (link->seen && (link->output_port!=info->output_port_id ||
                        link->input_port!=info->input_port_id)) ||
        (s->route_ready && (info->change_mask & PW_LINK_CHANGE_MASK_FORMAT))) {
        s->fault=1;return;
    }
    link->seen=1;
    link->output_port=info->output_port_id;link->input_port=info->input_port_id;
    link->active=info->state==PW_LINK_STATE_ACTIVE;
    if (s->route_ready && !link->active) s->fault=1;
}
static const struct pw_link_events owned_link_events={
    .version=PW_VERSION_LINK_EVENTS,.info=owned_link_info
};
static void registry_global(void *data,uint32_t id,uint32_t permissions,
    const char *type,uint32_t version,const struct spa_dict *props) {
    (void)permissions;
    struct aurora_pw *s=data;
    if (s->fault || !type || strcmp(type,PW_TYPE_INTERFACE_Link)!=0) return;
    uint32_t from=0,to=0;
    if (!prop_id(props,PW_KEY_LINK_OUTPUT_NODE,&from) || from!=s->own_node) return;
    if (!prop_id(props,PW_KEY_LINK_INPUT_NODE,&to) || to!=s->target_node ||
        s->route_ready || s->link_count>=AURORA_MAX_LINKS) {
        s->fault=1;return;
    }
    for (uint32_t i=0;i<s->link_count;i++) if (s->links[i].id==id) {s->fault=1;return;}
    struct owned_link *link=&s->links[s->link_count++];
    link->owner=s;link->id=id;
    link->proxy=pw_registry_bind(s->registry,id,PW_TYPE_INTERFACE_Link,
        version<PW_VERSION_LINK?version:PW_VERSION_LINK,0);
    if (!link->proxy || pw_link_add_listener(link->proxy,&link->listener,&owned_link_events,link)<0)
        s->fault=1;
}
static void registry_remove(void *data,uint32_t id) {
    struct aurora_pw *s=data;
    if (id==s->own_node || id==s->target_node) s->fault=1;
    for (uint32_t i=0;i<s->link_count;i++) if (s->links[i].id==id) s->fault=1;
}
static const struct pw_registry_events registry_events={
    .version=PW_VERSION_REGISTRY_EVENTS,.global=registry_global,.global_remove=registry_remove
};
static int exact_links(struct aurora_pw *s,uint32_t node) {
    if (s->fault || !node || node==PW_ID_ANY) return 0;
    if (!s->registry) {
        s->own_node=node;
        s->registry=pw_core_get_registry(s->core,PW_VERSION_REGISTRY,0);
        if (!s->registry || pw_registry_add_listener(s->registry,&s->registry_listener,&registry_events,s)<0) {
            s->fault=1;return 0;
        }
        s->registry_seq=pw_core_sync(s->core,PW_ID_CORE,0);
        if (s->registry_seq<0) s->fault=1;
        return 0;
    }
    if (s->own_node!=node) {s->fault=1;return 0;}
    if (!s->registry_done || !s->link_count) return 0;
    for (uint32_t i=0;i<s->link_count;i++) {
        if (!s->links[i].active) return 0;
        for (uint32_t j=0;j<i;j++)
            if (s->links[i].output_port==s->links[j].output_port &&
                s->links[i].input_port==s->links[j].input_port) {
                s->fault=1;return 0;
            }
    }
    s->route_ready=1;
    return 1;
}
static void state_changed(void *data, enum pw_stream_state old_state,
    enum pw_stream_state state, const char *error) {
    (void)old_state;(void)error;
    struct aurora_pw *s=data;
    s->streaming=(state==PW_STREAM_STATE_STREAMING);
    if (state==PW_STREAM_STATE_ERROR || (s->ever_streaming && !s->streaming)) {
        s->fault=1; /* a new engine activation is required after a cut */
        s->ready=0;
    }
    if (s->streaming) s->ever_streaming=1;
}
static void param_changed(void *data, uint32_t id, const struct spa_pod *param) {
    struct aurora_pw *s=data;
    if (id!=SPA_PARAM_Format) return;
    if (!param) {
        if (s->format_ok || s->ever_streaming || s->route_ready || s->pending) {
            s->fault=1;s->ready=0;
        }
        s->format_ok=0;
        return;
    }
    /* Mid-stream format renegotiation (e.g. BT profile or rate/channel switch)
     * invalidates the buffer ring and requires an explicit fresh stream. */
    if (s->ever_streaming || s->route_ready || s->pending) {
        s->fault=1;s->format_ok=0;s->ready=0;
        return;
    }
    struct spa_audio_info_raw audio={0};
    if (spa_format_audio_raw_parse(param,&audio)<0 ||
        (audio.flags & SPA_AUDIO_FLAG_UNPOSITIONED) ||
        audio.format!=SPA_AUDIO_FORMAT_S16 || audio.rate!=AURORA_RATE ||
        audio.channels!=2 || audio.position[0]!=SPA_AUDIO_CHANNEL_FL ||
        audio.position[1]!=SPA_AUDIO_CHANNEL_FR) {
        s->fault=1;s->ready=0;return;
    }
    s->format_ok=1;
    uint8_t pod[1024];
    struct spa_pod_builder b=SPA_POD_BUILDER_INIT(pod,sizeof(pod));
    const struct spa_pod *params[1];
    params[0]=spa_pod_builder_add_object(&b,SPA_TYPE_OBJECT_ParamBuffers,SPA_PARAM_Buffers,
        SPA_PARAM_BUFFERS_buffers, SPA_POD_CHOICE_RANGE_Int(8,2,16),
        SPA_PARAM_BUFFERS_blocks, SPA_POD_Int(1),
        SPA_PARAM_BUFFERS_size, SPA_POD_CHOICE_RANGE_Int((int)(AURORA_PREFERRED_FRAMES*AURORA_STRIDE),(int)AURORA_STRIDE,(int)(AURORA_MAX_FRAMES*AURORA_STRIDE)),
        SPA_PARAM_BUFFERS_stride, SPA_POD_Int((int)AURORA_STRIDE));
    if (!params[0] || pw_stream_update_params(s->stream,params,1)<0) {
        s->fault=1;s->ready=0;
    }
}
static void remove_buffer(void *data, struct pw_buffer *buffer) {
    struct aurora_pw *s=data;
    if (s->pending==buffer) { s->pending=NULL; s->pending_frames=0; }
    if (s->ever_streaming || s->route_ready) { s->fault=1; s->ready=0; }
}
static void process(void *data) {
    /* No RT_PROCESS flag. Rust dequeues/fills/queues on the same loop
     * thread immediately after this event, never from a foreign callback. */
    ((struct aurora_pw *)data)->ready=1;
}
static const struct pw_stream_events stream_events={
    .version=PW_VERSION_STREAM_EVENTS,.state_changed=state_changed,
    .param_changed=param_changed,.remove_buffer=remove_buffer,.process=process
};

void aurora_pw_init(void) { pw_init(NULL,NULL); }

void aurora_pw_close(struct aurora_pw *s) {
    if (!s) return;
    s->fault=1;s->ready=0;
    for (uint32_t i=0;i<s->link_count;i++)
        if (s->links[i].proxy) pw_proxy_destroy((struct pw_proxy *)s->links[i].proxy);
    if (s->registry) pw_proxy_destroy((struct pw_proxy *)s->registry);
    if (s->stream) {
        /* Destruction releases any dequeued buffer without publishing it. */
        pw_stream_destroy(s->stream);
    }
    if (s->core) pw_core_disconnect(s->core);
    if (s->context) pw_context_destroy(s->context);
    if (s->loop) {
        if (s->entered) pw_loop_leave(pw_main_loop_get_loop(s->loop));
        pw_main_loop_destroy(s->loop);
    }
    free(s);
}

struct aurora_pw *aurora_pw_open(uint64_t serial,uint32_t target_node) {
    if (serial==0 || !target_node || target_node==PW_ID_ANY) return NULL;
    struct aurora_pw *s=calloc(1,sizeof(*s));
    if (!s) return NULL;
    s->target_node=target_node;
    char target[32];snprintf(target,sizeof(target),"%llu",(unsigned long long)serial);
    s->loop=pw_main_loop_new(NULL);
    if (!s->loop) goto fail;
    s->context=pw_context_new(pw_main_loop_get_loop(s->loop),NULL,0);
    if (!s->context) goto fail;
    s->core=pw_context_connect(s->context,NULL,0);
    if (!s->core) goto fail;
    pw_core_add_listener(s->core,&s->core_listener,&core_events,s);
    struct pw_properties *props=pw_properties_new(
        PW_KEY_MEDIA_TYPE,"Audio", PW_KEY_MEDIA_CATEGORY,"Playback",
        PW_KEY_MEDIA_ROLE,"Communication", PW_KEY_TARGET_OBJECT,target,
        "node.dont-reconnect","true","node.dont-fallback","true",
        PW_KEY_NODE_LATENCY,"960/48000",NULL);
    if (!props) goto fail;
    s->stream=pw_stream_new(s->core,"Aurora Voice Output",props);
    if (!s->stream) goto fail;
    pw_stream_add_listener(s->stream,&s->stream_listener,&stream_events,s);
    uint8_t pod[1024];
    struct spa_pod_builder b=SPA_POD_BUILDER_INIT(pod,sizeof(pod));
    struct spa_audio_info_raw audio={0};
    audio.format=SPA_AUDIO_FORMAT_S16;audio.rate=AURORA_RATE;audio.channels=2;
    audio.position[0]=SPA_AUDIO_CHANNEL_FL;audio.position[1]=SPA_AUDIO_CHANNEL_FR;
    const struct spa_pod *params[1]={spa_format_audio_raw_build(&b,SPA_PARAM_EnumFormat,&audio)};
    if (!params[0] || pw_stream_connect(s->stream,PW_DIRECTION_OUTPUT,PW_ID_ANY,
        PW_STREAM_FLAG_AUTOCONNECT|PW_STREAM_FLAG_MAP_BUFFERS|PW_STREAM_FLAG_DONT_RECONNECT,
        params,1)<0) goto fail;
    pw_loop_enter(pw_main_loop_get_loop(s->loop));
    s->entered=1;
    return s;
fail:
    aurora_pw_close(s);return NULL;
}

/* Bounded polling by the owning Rust worker; never a blocking run loop. */
int aurora_pw_iterate(struct aurora_pw *s,int timeout_ms) {
    if (!s || s->fault || timeout_ms<0 || timeout_ms>20) return -1;
    int r=pw_loop_iterate(pw_main_loop_get_loop(s->loop),timeout_ms);
    return (r<0 || s->fault) ? -1 : 0;
}
int aurora_pw_identity(struct aurora_pw *s,uint32_t *cookie,uint32_t *node) {
    if (!s || s->fault || !cookie || !node) return -1;
    uint32_t id=pw_stream_get_node_id(s->stream);
    if (!s->streaming || !s->format_ok || !s->cookie || !id || id==PW_ID_ANY) return 0;
    if (!exact_links(s,id)) return s->fault ? -1 : 0;
    *cookie=s->cookie;*node=id;return 1;
}
int aurora_pw_clock(struct aurora_pw *s,struct aurora_pw_clock *out) {
    if (!s || !out || s->fault || !s->streaming || !s->format_ok || !s->route_ready) return 0;
    struct pw_time report={0};
    if (pw_stream_get_time_n(s->stream,&report,sizeof(report))<0) return 0;
    out->observed_ns=pw_stream_get_nsec(s->stream);
    out->report_ns=report.now;out->ticks=report.ticks;out->delay=report.delay;
    out->queued=report.queued;out->buffered=report.buffered;
    out->rate_num=report.rate.num;out->rate_denom=report.rate.denom;
    return 1;
}

/* 'requested' is in application frames. For an unspecified quantum keep
 * the established 20ms fallback, not the entire maximum writable plane. */
static uint32_t output_frames(uint32_t capacity_bytes,uint64_t requested) {
    uint32_t cap=capacity_bytes/AURORA_STRIDE;
    if (cap>AURORA_MAX_FRAMES) cap=AURORA_MAX_FRAMES;
    if (!requested) requested=AURORA_PREFERRED_FRAMES;
    return requested<cap ? (uint32_t)requested : cap;
}

int aurora_pw_begin(struct aurora_pw *s,uint32_t *nframes) {
    if (!s || s->fault || !nframes) return -1;
    if (!s->ready || !s->streaming || !s->format_ok || !s->route_ready || s->pending) return 0;
    s->ready=0;
    struct pw_buffer *b=pw_stream_dequeue_buffer(s->stream);
    if (!b) return 0;
    if (!b->buffer || b->buffer->n_datas!=1) goto invalid;
    struct spa_data *d=&b->buffer->datas[0];
    if (!d->data || !d->chunk || d->maxsize<AURORA_STRIDE) goto invalid;
    uint32_t n=output_frames(d->maxsize,b->requested);
    if (!n) goto invalid;
    s->pending=b;s->pending_frames=n;*nframes=n;
    return 1;
invalid:
    s->fault=1;return -1; /* owner destroys stream, never submits invalid PCM */
}
void aurora_pw_abort(struct aurora_pw *s) {
    if (s) {
        /* Stable 1.0.5 has no return_buffer. A terminal abort destroys
         * the stream rather than queueing an unadmitted old buffer. */
        s->fault=1;
        s->ready=0;
    }
}
/* Rust holds the exact per-stream media admission across this queue call.
 * A successful submission is NOT presentation. The timestamp only orders
 * the accepted sample counter against a later streaming clock report. */
int aurora_pw_submit(struct aurora_pw *s,const int16_t *samples,uint32_t n,uint64_t *accepted_ns) {
    if (!s || s->fault || !s->streaming || !s->format_ok || !s->route_ready || !s->pending ||
        !samples || !accepted_ns || !n || n!=s->pending_frames || n>AURORA_MAX_FRAMES) return -1;
    struct pw_buffer *b=s->pending;
    struct spa_data *d=&b->buffer->datas[0];
    if (!d->data || !d->chunk || n*AURORA_STRIDE>d->maxsize) {s->fault=1;return -1;}
    memcpy(d->data,samples,n*AURORA_STRIDE);
    d->chunk->offset=0;d->chunk->stride=AURORA_STRIDE;d->chunk->size=n*AURORA_STRIDE;
    b->size=n; /* pw_time.queued is now in actual application frames */
    s->pending=NULL;s->pending_frames=0;
    if (pw_stream_queue_buffer(s->stream,b)<0 || s->fault) {s->fault=1;return -1;}
    *accepted_ns=pw_stream_get_nsec(s->stream);
    return 1;
}
