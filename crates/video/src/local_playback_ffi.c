/* Narrow, owner-thread-only FFmpeg 8.1.4 ABI. No demux, I/O, child,
 * URL, plugin, hardware decoder, or sink. Layouts come only from official
 * headers; all symbols are bound at runtime with an exact version check. */
#define _GNU_SOURCE 1
#include <dlfcn.h>
#include <errno.h>
#include <limits.h>
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include <libavcodec/avcodec.h>
#include <libavcodec/version.h>
#include <libavutil/avutil.h>
#include <libavutil/channel_layout.h>
#include <libavutil/frame.h>
#include <libavutil/mem.h>
#include <libavutil/mathematics.h>
#include <libavutil/version.h>
#include <libswscale/swscale.h>
#include <libswscale/version.h>
#include <libswresample/swresample.h>
#include <libswresample/version.h>

#if LIBAVCODEC_VERSION_MAJOR != 62 || LIBAVUTIL_VERSION_MAJOR != 60 || LIBSWSCALE_VERSION_MAJOR != 9 || LIBSWRESAMPLE_VERSION_MAJOR != 6
#error wrong FFmpeg SDK
#endif

#define MAX_AU ((size_t)16 * 1024 * 1024)
#define MAX_DIM 4096
#define MAX_PCM 131072
#define RATE 48000
#define MAX_TIMESTAMP INT64_C(31536000000000)
#define BAD AVERROR_INVALIDDATA
#define EAGAIN_STATUS 1
#define EOF_STATUS 2

/* The test path is compiler-selected only in CI's isolated fixture build.
 * Production packages must always use this root and never an environment or
 * caller-provided path. */
#ifdef AURORA_CODEC_TEST_LIBDIR
#define LIBDIR AURORA_CODEC_TEST_LIBDIR
#else
#define LIBDIR "/usr/lib64"
#endif

#define CODEC_SYMS(X) \
    X(avcodec_version) X(avcodec_find_decoder_by_name) X(avcodec_alloc_context3) \
    X(avcodec_open2) X(avcodec_free_context) X(avcodec_send_packet) \
    X(avcodec_receive_frame) X(avcodec_flush_buffers) X(av_packet_alloc) \
    X(av_packet_free) X(av_packet_unref) X(av_new_packet)
#define UTIL_SYMS(X) \
    X(avutil_version) X(av_frame_alloc) X(av_frame_free) X(av_frame_unref) \
    X(av_mallocz) X(av_channel_layout_default) X(av_channel_layout_copy) \
    X(av_channel_layout_uninit) X(av_channel_layout_compare) X(av_channel_layout_check) \
    X(av_rescale_q)
#define SCALE_SYMS(X) X(swscale_version) X(sws_getCachedContext) X(sws_scale) X(sws_freeContext)
#define RESAMPLE_SYMS(X) X(swresample_version) X(swr_alloc_set_opts2) \
    X(swr_init) X(swr_convert) X(swr_get_out_samples) X(swr_get_delay) X(swr_free)
#define DECL(x) __typeof__(&x) x;

struct api {
    void *util, *codec, *scale, *resample;
    CODEC_SYMS(DECL)
    UTIL_SYMS(DECL)
    SCALE_SYMS(DECL)
    RESAMPLE_SYMS(DECL)
};
#undef DECL

static void unload(struct api *a) {
    if (a->codec) dlclose(a->codec);
    if (a->scale) dlclose(a->scale);
    if (a->resample) dlclose(a->resample);
    if (a->util) dlclose(a->util);
    memset(a, 0, sizeof *a);
}

/* Check canonical library and every ancestor for root ownership/non-writable
 * mode in production. Test libraries live in the reviewed CI temp root. */
static void *library(const char *path) {
    char actual[PATH_MAX];
    if (!realpath(path, actual)) return NULL;
    struct stat st;
    if (stat(actual, &st) || !S_ISREG(st.st_mode)) return NULL;
#ifndef AURORA_CODEC_TEST_LIBDIR
    if (strncmp(actual, "/usr/lib64/", 11) != 0 || st.st_uid != 0 || (st.st_mode & 022)) return NULL;
    char parent[PATH_MAX];
    memcpy(parent, actual, strlen(actual) + 1);
    for (char *p = strrchr(parent, '/'); p && p != parent; p = strrchr(parent, '/')) {
        *p = 0;
        if (stat(parent, &st) || !S_ISDIR(st.st_mode) || st.st_uid != 0 || (st.st_mode & 022)) return NULL;
    }
#else
    const size_t prefix = sizeof(LIBDIR) - 1;
    if (strncmp(actual, LIBDIR, prefix) || actual[prefix] != '/') return NULL;
#endif
    return dlopen(actual, RTLD_NOW | RTLD_LOCAL);
}

static int load(struct api *a) {
    memset(a, 0, sizeof *a);
    if (!(a->util = library(LIBDIR "/libavutil.so.60")) ||
        !(a->resample = library(LIBDIR "/libswresample.so.6")) ||
        !(a->scale = library(LIBDIR "/libswscale.so.9")) ||
        !(a->codec = library(LIBDIR "/libavcodec.so.62"))) goto fail;
#define U(x) do { if (!(a->x = (__typeof__(a->x))dlsym(a->util, #x))) goto fail; } while (0);
#define C(x) do { if (!(a->x = (__typeof__(a->x))dlsym(a->codec, #x))) goto fail; } while (0);
#define S(x) do { if (!(a->x = (__typeof__(a->x))dlsym(a->scale, #x))) goto fail; } while (0);
#define R(x) do { if (!(a->x = (__typeof__(a->x))dlsym(a->resample, #x))) goto fail; } while (0);
    UTIL_SYMS(U)
    CODEC_SYMS(C)
    SCALE_SYMS(S)
    RESAMPLE_SYMS(R)
#undef U
#undef C
#undef S
#undef R
    if (a->avutil_version() != LIBAVUTIL_VERSION_INT ||
        a->avcodec_version() != LIBAVCODEC_VERSION_INT ||
        a->swscale_version() != LIBSWSCALE_VERSION_INT ||
        a->swresample_version() != LIBSWRESAMPLE_VERSION_INT) goto fail;
    return 1;
fail:
    unload(a);
    return 0;
}

/* Kind is explicit and only software decoder names are considered. */
struct decoder {
    struct api a;
    AVCodecContext *ctx;
    AVPacket *pkt;
    AVFrame *frame;
    SwsContext *scale;
    SwrContext *resample;
    AVChannelLayout input_layout;
    int input_rate, input_format;
    uint32_t kind;
    uint8_t *buf;
    size_t capacity;
    int64_t audio_base;
    int64_t audio_emitted;
    int draining, codec_eof;
};

/* This is Aurora's own ABI, not a duplicate FFmpeg type. */
struct output {
    int64_t pts_us;
    uint32_t width, height, samples;
    size_t bytes;
    const void *data;
};

int aurora_codec_supported(void) {
    struct api a;
    if (!load(&a)) return 0;
    int ok = a.avcodec_find_decoder_by_name("h264") != NULL &&
             a.avcodec_find_decoder_by_name("aac") != NULL;
    unload(&a);
    return ok;
}

static void reset_conversion(struct decoder *d) {
    if (d->scale) d->a.sws_freeContext(d->scale);
    d->scale = NULL;
    if (d->resample) d->a.swr_free(&d->resample);
    d->a.av_channel_layout_uninit(&d->input_layout);
    d->input_rate = 0; d->input_format = -1;
    d->audio_base = AV_NOPTS_VALUE; d->audio_emitted = 0;
}

void aurora_codec_close(void *opaque) {
    struct decoder *d = opaque;
    if (!d) return;
    if (d->ctx && d->a.avcodec_free_context) d->a.avcodec_free_context(&d->ctx);
    if (d->pkt && d->a.av_packet_free) d->a.av_packet_free(&d->pkt);
    if (d->frame && d->a.av_frame_free) d->a.av_frame_free(&d->frame);
    if (d->a.av_channel_layout_uninit) reset_conversion(d);
    free(d->buf);
    unload(&d->a);
    free(d);
}

void *aurora_codec_open(uint32_t kind, const uint8_t *data, size_t len, int *err) {
    *err = 0;
    if ((kind == 1 && len) || (kind == 2 && (!data || len < 2 || len > 4096)) ||
        (kind != 1 && kind != 2)) { *err = BAD; return NULL; }
    struct decoder *d = calloc(1, sizeof *d);
    if (!d) { *err = AVERROR(ENOMEM); return NULL; }
    if (!load(&d->a)) { free(d); return NULL; }
    const AVCodec *codec = d->a.avcodec_find_decoder_by_name(kind == 1 ? "h264" : "aac");
    if (!codec) goto fail;
    d->kind = kind;
    d->audio_base = AV_NOPTS_VALUE;
    d->input_format = -1;
    d->ctx = d->a.avcodec_alloc_context3(codec);
    d->pkt = d->a.av_packet_alloc();
    d->frame = d->a.av_frame_alloc();
    if (!d->ctx || !d->pkt || !d->frame) { *err = AVERROR(ENOMEM); goto fail; }
    d->ctx->thread_count = 1;
    d->ctx->max_pixels = (int64_t)MAX_DIM * MAX_DIM;
    d->ctx->max_samples = MAX_PCM;
    d->ctx->pkt_timebase = (AVRational){1, 1000000};
    if (len) {
        d->ctx->extradata = d->a.av_mallocz(len + AV_INPUT_BUFFER_PADDING_SIZE);
        if (!d->ctx->extradata) { *err = AVERROR(ENOMEM); goto fail; }
        memcpy(d->ctx->extradata, data, len);
        d->ctx->extradata_size = (int)len;
    }
    *err = d->a.avcodec_open2(d->ctx, codec, NULL);
    if (*err < 0) goto fail;
    return d;
fail:
    aurora_codec_close(d);
    return NULL;
}

static int valid_ts(int64_t ts) {
    return ts == AV_NOPTS_VALUE || (ts >= -MAX_TIMESTAMP && ts <= MAX_TIMESTAMP);
}
int aurora_codec_submit(void *opaque, const uint8_t *bytes, size_t len, int64_t pts, int64_t dts) {
    struct decoder *d = opaque;
    if (!d || d->draining || !bytes || !len || len > MAX_AU || !valid_ts(pts) || !valid_ts(dts)) return BAD;
    d->a.av_packet_unref(d->pkt);
    int r = d->a.av_new_packet(d->pkt, (int)len);
    if (r < 0) return r;
    memcpy(d->pkt->data, bytes, len);
    d->pkt->pts = pts; d->pkt->dts = dts;
    d->pkt->time_base = (AVRational){1,1000000};
    r = d->a.avcodec_send_packet(d->ctx, d->pkt);
    d->a.av_packet_unref(d->pkt);
    return r == AVERROR(EAGAIN) ? EAGAIN_STATUS : r;
}
int aurora_codec_finish(void *opaque) {
    struct decoder *d = opaque;
    if (!d) return BAD;
    if (d->draining) return 0;
    int r = d->a.avcodec_send_packet(d->ctx, NULL);
    if (r == AVERROR(EAGAIN)) return EAGAIN_STATUS;
    if (r < 0 && r != AVERROR_EOF) return r;
    d->draining = 1;
    return 0;
}

static int reserve(struct decoder *d, size_t n) {
    if (!n || n > (size_t)MAX_DIM * MAX_DIM * 4 + 64) return BAD;
    if (n > d->capacity) {
        void *p = realloc(d->buf, n);
        if (!p) return AVERROR(ENOMEM);
        d->buf = p; d->capacity = n;
    }
    return 0;
}
static int64_t timestamp(struct decoder *d) {
    const AVFrame *f = d->frame;
    if (f->pts == AV_NOPTS_VALUE) return AV_NOPTS_VALUE;
    if (f->time_base.num > 0 && f->time_base.den > 0)
        return d->a.av_rescale_q(f->pts, f->time_base, (AVRational){1,1000000});
    return f->pts; /* pkt_timebase was set to microseconds */
}
static int convert_video(struct decoder *d, struct output *o) {
    const AVFrame *f = d->frame;
    int w = f->width, h = f->height;
    if (w <= 0 || h <= 0 || w > MAX_DIM || h > MAX_DIM || !f->data[0]) return BAD;
    size_t n = (size_t)w * (size_t)h * 4;
    /* swscale may require vector padding beyond last active row. */
    int stride = (w * 4 + 63) & ~63;
    int r = reserve(d, (size_t)stride * h + 64);
    if (r < 0) return r;
    d->scale = d->a.sws_getCachedContext(d->scale, w,h,f->format,w,h,AV_PIX_FMT_RGBA,
                                        SWS_BILINEAR,NULL,NULL,NULL);
    if (!d->scale) return BAD;
    uint8_t *planes[4] = {d->buf,NULL,NULL,NULL};
    int strides[4] = {stride,0,0,0};
    r = d->a.sws_scale(d->scale, (const uint8_t * const*)f->data, f->linesize, 0,h,planes,strides);
    if (r != h) return BAD;
    if (stride != w * 4)
        for (int y=1; y<h; ++y) memmove(d->buf+(size_t)y*w*4,d->buf+(size_t)y*stride,(size_t)w*4);
    o->pts_us = timestamp(d);
    if (!valid_ts(o->pts_us)) return BAD;
    o->width=(uint32_t)w; o->height=(uint32_t)h; o->bytes=n; o->data=d->buf;
    return 0;
}

static int prepare_audio(struct decoder *d, const AVFrame *f) {
    if (f->sample_rate < 8000 || f->sample_rate > 192000 || f->nb_samples <= 0 ||
        f->nb_samples > MAX_PCM || !f->extended_data || f->ch_layout.nb_channels < 1 ||
        f->ch_layout.nb_channels > 8 || !d->a.av_channel_layout_check(&f->ch_layout)) return BAD;
    if (d->resample) {
        /* Do not silently lose buffered audio across a format change. */
        return d->input_rate == f->sample_rate && d->input_format == f->format &&
            d->a.av_channel_layout_compare(&d->input_layout,&f->ch_layout)==0 ? 0 : BAD;
    }
    AVChannelLayout out_layout = {0};
    d->a.av_channel_layout_default(&out_layout, 2);
    int r = d->a.av_channel_layout_copy(&d->input_layout,&f->ch_layout);
    if (r >= 0) r = d->a.swr_alloc_set_opts2(&d->resample,&out_layout,AV_SAMPLE_FMT_FLT,RATE,
        &d->input_layout,f->format,f->sample_rate,0,NULL);
    d->a.av_channel_layout_uninit(&out_layout);
    if (r < 0) return r;
    r=d->a.swr_init(d->resample);
    if (r<0) return r;
    d->input_rate=f->sample_rate; d->input_format=f->format;
    return 0;
}
static int convert_audio(struct decoder *d, const AVFrame *f, struct output *o) {
    if (f) {
        int r = prepare_audio(d,f);
        if (r<0) return r;
        int64_t pts=timestamp(d);
        if (!valid_ts(pts)) return BAD;
        if (pts != AV_NOPTS_VALUE) {
            int64_t delay=d->a.swr_get_delay(d->resample,d->input_rate);
            if (delay<0 || delay>MAX_PCM) return BAD;
            d->audio_base=pts-d->a.av_rescale_q(delay,(AVRational){1,d->input_rate},(AVRational){1,1000000});
            d->audio_emitted=0;
        }
    } else if (!d->resample) return EOF_STATUS;
    int capacity=d->a.swr_get_out_samples(d->resample,f?f->nb_samples:0);
    if (capacity<0 || capacity>MAX_PCM) return BAD;
    if (!capacity) return f ? EAGAIN_STATUS : EOF_STATUS;
    int r=reserve(d,(size_t)capacity*2*sizeof(float));
    if (r<0) return r;
    uint8_t *dest[1]={d->buf};
    r=d->a.swr_convert(d->resample,dest,capacity,f?(const uint8_t **)f->extended_data:NULL,f?f->nb_samples:0);
    if (r<0) return r;
    if (r>capacity) return BAD;
    if (!r) return f ? EAGAIN_STATUS : EOF_STATUS;
    o->pts_us=d->audio_base==AV_NOPTS_VALUE?AV_NOPTS_VALUE:
        d->audio_base+d->a.av_rescale_q(d->audio_emitted,(AVRational){1,RATE},(AVRational){1,1000000});
    if (!valid_ts(o->pts_us) || d->audio_emitted > INT64_C(31536000)*RATE-r) return BAD;
    d->audio_emitted+=r;
    o->samples=(uint32_t)r; o->bytes=(size_t)r*2*sizeof(float); o->data=d->buf;
    return 0;
}

int aurora_codec_receive(void *opaque, struct output *o) {
    struct decoder *d=opaque;
    if (!d || !o) return BAD;
    memset(o,0,sizeof *o); o->pts_us=AV_NOPTS_VALUE;
    /* One packet may yield multiple frames. A resampler that has not yet
     * emitted samples is not evidence that the decoder needs another AU. */
    for (int i=0; i<64; ++i) {
        if (d->codec_eof) return d->kind==2 ? convert_audio(d,NULL,o) : EOF_STATUS;
        int r=d->a.avcodec_receive_frame(d->ctx,d->frame);
        if (r==AVERROR(EAGAIN)) return EAGAIN_STATUS;
        if (r==AVERROR_EOF) { d->codec_eof=1; continue; }
        if (r<0) return r;
        if (d->kind==1 && (d->frame->flags & AV_FRAME_FLAG_DISCARD)) {
            /* Reference/preroll frames marked for discard are not pictures
             * the managed player may use as its presented last frame. */
            d->a.av_frame_unref(d->frame);
            continue;
        }
        if (d->kind==1 && ((d->frame->flags & AV_FRAME_FLAG_CORRUPT) || d->frame->decode_error_flags))
            r=BAD;
        else
            r=d->kind==1 ? convert_video(d,o) : convert_audio(d,d->frame,o);
        d->a.av_frame_unref(d->frame);
        if (r!=EAGAIN_STATUS) return r;
    }
    return BAD;
}

int aurora_codec_flush(void *opaque) {
    struct decoder *d=opaque;
    if (!d) return BAD;
    d->a.avcodec_flush_buffers(d->ctx);
    d->a.av_packet_unref(d->pkt);
    d->a.av_frame_unref(d->frame);
    reset_conversion(d);
    d->draining=0; d->codec_eof=0;
    return 0;
}

#ifdef AURORA_CODEC_TEST_LIBDIR
/* CI-only fixture generator. Encode a newly allocated zero-valued PCM
 * buffer. No files, sound device, network, music, or external programs.
 * The returned ASC and AU belong solely to the test. */
int aurora_codec_test_aac(uint8_t *asc, size_t *asc_len, uint8_t *au, size_t *au_len) {
    struct api a;
    if (!load(&a)) return BAD;
    __typeof__(&avcodec_find_encoder_by_name) find =
        (__typeof__(find))dlsym(a.codec,"avcodec_find_encoder_by_name");
    __typeof__(&avcodec_send_frame) send =
        (__typeof__(send))dlsym(a.codec,"avcodec_send_frame");
    __typeof__(&avcodec_receive_packet) recv =
        (__typeof__(recv))dlsym(a.codec,"avcodec_receive_packet");
    __typeof__(&av_frame_get_buffer) get =
        (__typeof__(get))dlsym(a.util,"av_frame_get_buffer");
    AVCodecContext *ctx=NULL; AVFrame *f=NULL; AVPacket *p=NULL;
    int ret=BAD;
    if (!find || !send || !recv || !get) goto done;
    const AVCodec *codec=find("aac");
    if (!codec) goto done;
    ctx=a.avcodec_alloc_context3(codec); f=a.av_frame_alloc(); p=a.av_packet_alloc();
    if (!ctx || !f || !p) goto done;
    ctx->sample_fmt=AV_SAMPLE_FMT_FLTP; ctx->sample_rate=48000;
    ctx->time_base=(AVRational){1,48000}; ctx->bit_rate=64000;
    ctx->flags|=AV_CODEC_FLAG_GLOBAL_HEADER;
    a.av_channel_layout_default(&ctx->ch_layout,2);
    if (a.avcodec_open2(ctx,codec,NULL)<0 || ctx->frame_size<=0 || ctx->frame_size>4096 ||
        ctx->extradata_size<=0 || (size_t)ctx->extradata_size>*asc_len) goto done;
    memcpy(asc,ctx->extradata,ctx->extradata_size); *asc_len=(size_t)ctx->extradata_size;
    f->format=ctx->sample_fmt; f->sample_rate=ctx->sample_rate; f->nb_samples=ctx->frame_size;
    if (a.av_channel_layout_copy(&f->ch_layout,&ctx->ch_layout)<0 || get(f,0)<0) goto done;
    memset(f->extended_data[0],0,(size_t)f->nb_samples*sizeof(float));
    memset(f->extended_data[1],0,(size_t)f->nb_samples*sizeof(float));
    f->pts=0;
    if (send(ctx,f)<0) goto done;
    f->pts=f->nb_samples;
    if (send(ctx,f)<0) goto done;
    int r=recv(ctx,p);
    if (r==AVERROR(EAGAIN)) {
        if (send(ctx,NULL)<0) goto done;
        r=recv(ctx,p);
    }
    if (r<0 || p->size<=0 || (size_t)p->size>*au_len) goto done;
    memcpy(au,p->data,p->size); *au_len=(size_t)p->size; ret=0;
done:
    if (p) a.av_packet_free(&p);
    if (f) a.av_frame_free(&f);
    if (ctx) a.avcodec_free_context(&ctx);
    unload(&a);
    return ret;
}
#endif
