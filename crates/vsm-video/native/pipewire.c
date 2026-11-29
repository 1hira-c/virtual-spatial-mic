/* Independent PipeWire consumer using the public PipeWire/SPA and EGL APIs.
 * SPDX-License-Identifier: MIT */
#define _GNU_SOURCE
#include "video.h"
#include <pipewire/pipewire.h>
#include <spa/param/video/format-utils.h>
#include <spa/buffer/meta.h>
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <GLES2/gl2ext.h>
#include <drm_fourcc.h>
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/mman.h>
#include <time.h>

struct entry {
    uint32_t id, client;
    uint64_t serial;
    char *name, *app;
    struct entry *next;
};
struct receiver {
    struct pw_main_loop *loop;
    struct pw_context *context;
    struct pw_core *core;
    struct pw_registry *registry;
    struct pw_stream *stream;
    struct spa_hook core_hook, registry_hook, stream_hook;
    struct entry *entries;
    int sync, done, gone;
    uint32_t node;
    char error[512];
    struct spa_video_info_raw format;
    uint8_t *pixels;
    size_t capacity;
    int fresh;
    int64_t acquired;
    EGLDisplay display;
    EGLContext egl_context;
    PFNEGLCREATEIMAGEKHRPROC create_image;
    PFNEGLDESTROYIMAGEKHRPROC destroy_image;
    PFNGLEGLIMAGETARGETTEXTURE2DOESPROC image_texture;
    PFNEGLQUERYDMABUFMODIFIERSEXTPROC query_modifiers;
};
static pthread_once_t init_once = PTHREAD_ONCE_INIT;
static pthread_once_t egl_once = PTHREAD_ONCE_INIT;
static EGLDisplay shared_display = EGL_NO_DISPLAY;
static void init_pw(void) { pw_init(NULL, NULL); }
static void init_display(void) {
    EGLDisplay display = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
    if (display != EGL_NO_DISPLAY && eglInitialize(display, NULL, NULL)) shared_display = display;
}
static int64_t monotonic_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (int64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}
static const char *prop(const struct spa_dict *props, const char *key) {
    const char *p = props ? spa_dict_lookup(props, key) : NULL;
    return p ? p : "";
}
static void core_done(void *data, uint32_t id, int seq) {
    struct receiver *r = data;
    if (id == PW_ID_CORE && seq == r->sync) r->done = 1;
}
static void core_error(void *data, uint32_t id, int seq, int res, const char *message) {
    (void)id; (void)seq; (void)res;
    struct receiver *r = data;
    snprintf(r->error, sizeof(r->error), "PipeWire: %s", message);
}
static const struct pw_core_events core_events = {
    PW_VERSION_CORE_EVENTS, .done = core_done, .error = core_error,
};
static void global(void *data, uint32_t id, uint32_t permissions,
                   const char *type, uint32_t version, const struct spa_dict *props) {
    (void)permissions; (void)version;
    struct receiver *r = data;
    int client = strcmp(type, PW_TYPE_INTERFACE_Client) == 0;
    int node = strcmp(type, PW_TYPE_INTERFACE_Node) == 0;
    if (!client && !(node && strcmp(prop(props, PW_KEY_MEDIA_CLASS), "Stream/Output/Video") == 0))
        return;
    struct entry *e = calloc(1, sizeof(*e));
    if (!e) { snprintf(r->error, sizeof(r->error), "Out of memory"); return; }
    e->id = id;
    e->client = client ? UINT32_MAX : (uint32_t)strtoul(prop(props, PW_KEY_CLIENT_ID), NULL, 10);
    e->serial = strtoull(prop(props, PW_KEY_OBJECT_SERIAL), NULL, 10);
    e->name = strdup(prop(props, PW_KEY_NODE_NICK));
    if (node && e->name && !*e->name) { free(e->name); e->name = strdup(prop(props, PW_KEY_MEDIA_NAME)); }
    // Registry globals omit most client properties. libfunnel puts the app ID
    // into node.name, so recognize that stable namespace directly as well.
    e->app = strdup(prop(props, node ? PW_KEY_NODE_NAME : PW_KEY_APP_ID));
    if (e->app && !*e->app) { free(e->app); e->app = strdup(prop(props, PW_KEY_APP_PROCESS_BINARY)); }
    if (!e->name || !e->app) { free(e->name); free(e->app); free(e); snprintf(r->error, sizeof(r->error), "Out of memory"); return; }
    e->next = r->entries;
    r->entries = e;
}
static void global_remove(void *data, uint32_t id) {
    struct receiver *r = data;
    if (r->stream && id == r->node) r->gone = 1;
    struct entry **cursor = &r->entries;
    while (*cursor) {
        struct entry *e = *cursor;
        if (e->id == id) {
            *cursor = e->next; free(e->name); free(e->app); free(e); break;
        }
        cursor = &e->next;
    }
}
static const struct pw_registry_events registry_events = {
    PW_VERSION_REGISTRY_EVENTS, .global = global, .global_remove = global_remove,
};
void vsm_pw_close(void *handle) {
    struct receiver *r = handle;
    if (!r) return;
    if (r->stream) pw_stream_destroy(r->stream);
    if (r->registry) pw_proxy_destroy((struct pw_proxy *)r->registry);
    if (r->core) pw_core_disconnect(r->core);
    if (r->context) pw_context_destroy(r->context);
    if (r->loop) pw_main_loop_destroy(r->loop);
    while (r->entries) {
        struct entry *e = r->entries;
        r->entries = e->next; free(e->name); free(e->app); free(e);
    }
    if (r->display != EGL_NO_DISPLAY) {
        eglMakeCurrent(r->display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
        if (r->egl_context != EGL_NO_CONTEXT) eglDestroyContext(r->display, r->egl_context);
        // EGLDisplay is process-global. Keep its single initialization alive:
        // terminating a closing preview's display would invalidate a concurrent
        // recording context during the preview -> recording handoff.
    }
    free(r->pixels);
    free(r);
}
static struct receiver *connect_pw(char *error, size_t size) {
    pthread_once(&init_once, init_pw);
    struct receiver *r = calloc(1, sizeof(*r));
    if (!r) { snprintf(error, size, "Out of memory"); return NULL; }
    r->loop = pw_main_loop_new(NULL);
    if (!r->loop) goto fail;
    r->context = pw_context_new(pw_main_loop_get_loop(r->loop), NULL, 0);
    if (!r->context) goto fail;
    r->core = pw_context_connect(r->context, NULL, 0);
    if (!r->core) goto fail;
    pw_core_add_listener(r->core, &r->core_hook, &core_events, r);
    r->registry = pw_core_get_registry(r->core, PW_VERSION_REGISTRY, 0);
    if (!r->registry) goto fail;
    pw_registry_add_listener(r->registry, &r->registry_hook, &registry_events, r);
    r->sync = pw_core_sync(r->core, PW_ID_CORE, 0);
    int64_t deadline = monotonic_ns() + 2000000000;
    while (!r->done && !r->error[0] && monotonic_ns() < deadline)
        if (pw_loop_iterate(pw_main_loop_get_loop(r->loop), 20) < 0) break;
    if (!r->done || r->error[0]) goto fail;
    return r;
fail:
    snprintf(error, size, "%s", r->error[0] ? r->error : "Cannot connect to PipeWire (2 s timeout)");
    vsm_pw_close(r);
    return NULL;
}
static int spout_app(const char *app) {
    return strncasecmp(app, "spout2pw.", 9) == 0 || strcasecmp(app, "Spout2PW") == 0 || strncasecmp(app, "yt.lina.spout2pw", 15) == 0;
}
static int is_sender(struct receiver *r, struct entry *e) {
    if (e->client == UINT32_MAX || !e->serial || !*e->name) return 0;
    if (spout_app(e->app)) return 1;
    for (struct entry *c = r->entries; c; c = c->next)
        if (c->id == e->client && c->client == UINT32_MAX && spout_app(c->app)) return 1;
    return 0;
}
int vsm_pw_list(void *data, vsm_sender_cb cb, char *error, size_t size) {
    struct receiver *r = connect_pw(error, size);
    if (!r) return -1;
    for (struct entry *e = r->entries; e; e = e->next)
        if (is_sender(r, e)) cb(data, e->id, e->serial, e->name);
    vsm_pw_close(r);
    return 0;
}
static int init_egl(struct receiver *r) {
    pthread_once(&egl_once, init_display);
    r->display = shared_display;
    if (r->display == EGL_NO_DISPLAY) return -1;
    const char *extensions = eglQueryString(r->display, EGL_EXTENSIONS);
    if (!extensions || !strstr(extensions, "EGL_EXT_image_dma_buf_import")) return -1;
    if (!eglBindAPI(EGL_OPENGL_ES_API)) return -1;
    EGLint attrs[] = {EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_NONE};
    EGLConfig config;
    EGLint count;
    if (!eglChooseConfig(r->display, attrs, &config, 1, &count) || !count) return -1;
    EGLint context_attrs[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    r->egl_context = eglCreateContext(r->display, config, EGL_NO_CONTEXT, context_attrs);
    if (r->egl_context == EGL_NO_CONTEXT || !eglMakeCurrent(r->display, EGL_NO_SURFACE, EGL_NO_SURFACE, r->egl_context)) return -1;
    r->create_image = (PFNEGLCREATEIMAGEKHRPROC)eglGetProcAddress("eglCreateImageKHR");
    r->destroy_image = (PFNEGLDESTROYIMAGEKHRPROC)eglGetProcAddress("eglDestroyImageKHR");
    r->image_texture = (PFNGLEGLIMAGETARGETTEXTURE2DOESPROC)eglGetProcAddress("glEGLImageTargetTexture2DOES");
    r->query_modifiers = (PFNEGLQUERYDMABUFMODIFIERSEXTPROC)eglGetProcAddress("eglQueryDmaBufModifiersEXT");
    return r->create_image && r->destroy_image && r->image_texture ? 0 : -1;
}
static uint32_t drm_format(uint32_t spa) {
    switch (spa) {
    case SPA_VIDEO_FORMAT_BGRA: return DRM_FORMAT_ARGB8888;
    case SPA_VIDEO_FORMAT_BGRx: return DRM_FORMAT_XRGB8888;
    case SPA_VIDEO_FORMAT_RGBA: return DRM_FORMAT_ABGR8888;
    case SPA_VIDEO_FORMAT_RGBx: return DRM_FORMAT_XBGR8888;
    default: return 0;
    }
}
static int copy_dma(struct receiver *r, struct spa_buffer *buffer) {
    if (!r->create_image || buffer->n_datas > 4) return -1;
    EGLint attrs[64];
    unsigned a = 0;
#define ATTR(k, v) do { attrs[a++] = (k); attrs[a++] = (v); } while (0)
    ATTR(EGL_WIDTH, r->format.size.width); ATTR(EGL_HEIGHT, r->format.size.height);
    ATTR(EGL_LINUX_DRM_FOURCC_EXT, drm_format(r->format.format));
    const EGLint fds[] = {EGL_DMA_BUF_PLANE0_FD_EXT, EGL_DMA_BUF_PLANE1_FD_EXT, EGL_DMA_BUF_PLANE2_FD_EXT, EGL_DMA_BUF_PLANE3_FD_EXT};
    const EGLint offsets[] = {EGL_DMA_BUF_PLANE0_OFFSET_EXT, EGL_DMA_BUF_PLANE1_OFFSET_EXT, EGL_DMA_BUF_PLANE2_OFFSET_EXT, EGL_DMA_BUF_PLANE3_OFFSET_EXT};
    const EGLint pitches[] = {EGL_DMA_BUF_PLANE0_PITCH_EXT, EGL_DMA_BUF_PLANE1_PITCH_EXT, EGL_DMA_BUF_PLANE2_PITCH_EXT, EGL_DMA_BUF_PLANE3_PITCH_EXT};
    const EGLint lows[] = {EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT, EGL_DMA_BUF_PLANE1_MODIFIER_LO_EXT, EGL_DMA_BUF_PLANE2_MODIFIER_LO_EXT, EGL_DMA_BUF_PLANE3_MODIFIER_LO_EXT};
    const EGLint highs[] = {EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT, EGL_DMA_BUF_PLANE1_MODIFIER_HI_EXT, EGL_DMA_BUF_PLANE2_MODIFIER_HI_EXT, EGL_DMA_BUF_PLANE3_MODIFIER_HI_EXT};
    for (uint32_t i = 0; i < buffer->n_datas; i++) {
        struct spa_data *d = &buffer->datas[i];
        if (d->type != SPA_DATA_DmaBuf || d->fd < 0 || !d->chunk || d->chunk->stride <= 0) return -1;
        ATTR(fds[i], d->fd); ATTR(offsets[i], d->mapoffset + d->chunk->offset); ATTR(pitches[i], d->chunk->stride);
        if (r->format.modifier != DRM_FORMAT_MOD_INVALID) {
            ATTR(lows[i], (uint32_t)r->format.modifier);
            ATTR(highs[i], (uint32_t)(r->format.modifier >> 32));
        }
    }
    attrs[a++] = EGL_NONE;
#undef ATTR
    EGLImageKHR image = r->create_image(r->display, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, attrs);
    if (image == EGL_NO_IMAGE_KHR) return -1;
    GLuint texture, fbo;
    glGenTextures(1, &texture); glBindTexture(GL_TEXTURE_2D, texture);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
    r->image_texture(GL_TEXTURE_2D, image);
    glGenFramebuffers(1, &fbo); glBindFramebuffer(GL_FRAMEBUFFER, fbo);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
    int ok = glCheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE;
    if (ok) {
        glReadPixels(0, 0, r->format.size.width, r->format.size.height, GL_RGBA, GL_UNSIGNED_BYTE, r->pixels);
        ok = glGetError() == GL_NO_ERROR;
        for (size_t i = 0; ok && i < r->capacity; i += 4) {
            uint8_t red = r->pixels[i]; r->pixels[i] = r->pixels[i + 2]; r->pixels[i + 2] = red; r->pixels[i + 3] = 255;
        }
    }
    glBindFramebuffer(GL_FRAMEBUFFER, 0); glDeleteFramebuffers(1, &fbo); glDeleteTextures(1, &texture);
    r->destroy_image(r->display, image);
    return ok ? 0 : -1;
}
static void process(void *data) {
    struct receiver *r = data;
    struct pw_buffer *b, *last = NULL;
    while ((b = pw_stream_dequeue_buffer(r->stream))) {
        if (last) pw_stream_queue_buffer(r->stream, last);
        last = b;
    }
    if (!last) return;
    int64_t acquired = monotonic_ns();
    struct spa_buffer *buffer = last->buffer;
    struct spa_meta_header *header = spa_buffer_find_meta_data(buffer, SPA_META_Header, sizeof(*header));
    if (!r->capacity || !buffer->n_datas || (header && header->flags & SPA_META_HEADER_FLAG_CORRUPTED)) goto out;
    struct spa_data *d = &buffer->datas[0];
    int copied = -1;
    if (d->type == SPA_DATA_DmaBuf) {
        copied = copy_dma(r, buffer);
    } else if (d->chunk && d->chunk->size && d->chunk->stride > 0) {
        void *mapped = MAP_FAILED;
        const uint8_t *src = d->data;
        size_t map_size = (size_t)d->mapoffset + d->maxsize;
        if (!src && d->type == SPA_DATA_MemFd && d->fd >= 0) {
            mapped = mmap(NULL, map_size, PROT_READ, MAP_SHARED, d->fd, 0);
            if (mapped != MAP_FAILED) src = (uint8_t *)mapped + d->mapoffset;
        }
        size_t row = (size_t)r->format.size.width * 4;
        size_t stride = d->chunk->stride;
        size_t needed = (r->format.size.height - 1) * stride + row;
        if (src && stride >= row && d->chunk->offset <= d->maxsize && needed <= d->maxsize - d->chunk->offset && needed <= d->chunk->size) {
            for (uint32_t y = 0; y < r->format.size.height; y++)
                memcpy(r->pixels + y * row, src + d->chunk->offset + y * stride, row);
            int swap = r->format.format == SPA_VIDEO_FORMAT_RGBA || r->format.format == SPA_VIDEO_FORMAT_RGBx;
            for (size_t i = 0; i < r->capacity; i += 4) {
                if (swap) { uint8_t red = r->pixels[i]; r->pixels[i] = r->pixels[i + 2]; r->pixels[i + 2] = red; }
                r->pixels[i + 3] = 255;
            }
            copied = 0;
        }
        if (mapped != MAP_FAILED) munmap(mapped, map_size);
    }
    if (copied < 0) snprintf(r->error, sizeof(r->error), "Cannot read PipeWire video buffer (type %u, format %u, modifier 0x%llx)", d->type, r->format.format, (unsigned long long)r->format.modifier);
    else { r->fresh = 1; r->acquired = acquired; }
out:
    pw_stream_queue_buffer(r->stream, last);
}
static void param_changed(void *data, uint32_t id, const struct spa_pod *param) {
    struct receiver *r = data;
    if (!param || id != SPA_PARAM_Format) return;
    struct spa_video_info_raw format = {0};
    if (spa_format_video_raw_parse(param, &format) < 0 || !drm_format(format.format) ||
        !format.size.width || !format.size.height || format.size.width > 4096 || format.size.height > 4096) {
        snprintf(r->error, sizeof(r->error), "Unsupported PipeWire video format or dimensions"); return;
    }
    size_t capacity = (size_t)format.size.width * format.size.height * 4;
    uint8_t *pixels = realloc(r->pixels, capacity);
    if (!pixels) { snprintf(r->error, sizeof(r->error), "Out of memory"); return; }
    r->pixels = pixels; r->capacity = capacity; r->format = format; r->fresh = 0;
    uint8_t bytes[1024];
    struct spa_pod_builder builder = SPA_POD_BUILDER_INIT(bytes, sizeof(bytes));
    const struct spa_pod *params[2];
    params[0] = spa_pod_builder_add_object(&builder, SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers,
        SPA_PARAM_BUFFERS_buffers, SPA_POD_CHOICE_RANGE_Int(4, 2, 16),
        SPA_PARAM_BUFFERS_dataType, SPA_POD_CHOICE_FLAGS_Int((format.flags & SPA_VIDEO_FLAG_MODIFIER) ? (1 << SPA_DATA_DmaBuf) : ((1 << SPA_DATA_MemFd) | (1 << SPA_DATA_MemPtr))));
    params[1] = spa_pod_builder_add_object(&builder, SPA_TYPE_OBJECT_ParamMeta, SPA_PARAM_Meta,
        SPA_PARAM_META_type, SPA_POD_Id(SPA_META_Header), SPA_PARAM_META_size, SPA_POD_Int(sizeof(struct spa_meta_header)));
    pw_stream_update_params(r->stream, params, 2);
}
static void state_changed(void *data, enum pw_stream_state old, enum pw_stream_state state, const char *error) {
    (void)old;
    struct receiver *r = data;
    if (state == PW_STREAM_STATE_ERROR) snprintf(r->error, sizeof(r->error), "PipeWire stream: %s", error ? error : "error");
    if (state == PW_STREAM_STATE_UNCONNECTED) r->gone = 1;
}
static const struct pw_stream_events stream_events = {
    PW_VERSION_STREAM_EVENTS, .state_changed = state_changed, .param_changed = param_changed, .process = process,
};
void *vsm_pw_open(uint64_t serial, char *error, size_t size) {
    struct receiver *r = connect_pw(error, size);
    if (!r) return NULL;
    struct entry *e;
    for (e = r->entries; e; e = e->next) if (e->serial == serial && is_sender(r, e)) break;
    if (!e) { snprintf(error, size, "Spout2PW sender disappeared"); goto fail; }
    r->node = e->id;
    int have_egl = init_egl(r) == 0;
    char target[32]; snprintf(target, sizeof(target), "%llu", (unsigned long long)serial);
    // Registry removal below owns the end-of-sender notification. Let the
    // session manager leave this receiver unlinked until we close it, rather
    // than racing global_remove with a fatal "defined target not found" error.
    // Keep both target pinning and dont-fallback: never switch to another feed.
    struct pw_properties *props = pw_properties_new(PW_KEY_MEDIA_TYPE, "Video", PW_KEY_MEDIA_CATEGORY, "Capture",
        PW_KEY_MEDIA_ROLE, "Production", PW_KEY_TARGET_OBJECT, target, PW_KEY_NODE_NAME, "vsm.spout2pw.receiver",
        PW_KEY_NODE_DONT_RECONNECT, "true", "node.dont-fallback", "true", "node.linger", "true", NULL);
    r->stream = pw_stream_new(r->core, "VSM Spout2PW receiver", props);
    if (!r->stream) { snprintf(error, size, "Cannot create PipeWire stream"); goto fail; }
    pw_stream_add_listener(r->stream, &r->stream_hook, &stream_events, r);
    uint8_t bytes[32768];
    struct spa_pod_builder builder = SPA_POD_BUILDER_INIT(bytes, sizeof(bytes));
    const struct spa_pod *params[8]; unsigned n = 0;
    const uint32_t formats[] = {SPA_VIDEO_FORMAT_BGRA, SPA_VIDEO_FORMAT_BGRx, SPA_VIDEO_FORMAT_RGBA, SPA_VIDEO_FORMAT_RGBx};
    for (unsigned i = 0; i < 4; i++) {
        if (have_egl) {
            EGLuint64KHR mods[128]; EGLBoolean external[128]; EGLint count = 0;
            if (r->query_modifiers) r->query_modifiers(r->display, drm_format(formats[i]), 128, mods, external, &count);
            uint64_t usable[129]; unsigned used = 0;
            for (int j = 0; j < count && j < 128; j++) if (!external[j]) usable[used++] = mods[j];
            if (!used) usable[used++] = DRM_FORMAT_MOD_LINEAR;
            struct spa_pod_frame object, choice;
            spa_pod_builder_push_object(&builder, &object, SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat);
            spa_pod_builder_add(&builder, SPA_FORMAT_mediaType, SPA_POD_Id(SPA_MEDIA_TYPE_video),
                SPA_FORMAT_mediaSubtype, SPA_POD_Id(SPA_MEDIA_SUBTYPE_raw), SPA_FORMAT_VIDEO_format, SPA_POD_Id(formats[i]), 0);
            spa_pod_builder_prop(&builder, SPA_FORMAT_VIDEO_modifier, SPA_POD_PROP_FLAG_MANDATORY | SPA_POD_PROP_FLAG_DONT_FIXATE);
            spa_pod_builder_push_choice(&builder, &choice, SPA_CHOICE_Enum, 0);
            spa_pod_builder_long(&builder, usable[0]);
            for (unsigned j = 0; j < used; j++) spa_pod_builder_long(&builder, usable[j]);
            spa_pod_builder_pop(&builder, &choice);
            params[n++] = spa_pod_builder_pop(&builder, &object);
        }
        params[n++] = spa_pod_builder_add_object(&builder, SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat,
            SPA_FORMAT_mediaType, SPA_POD_Id(SPA_MEDIA_TYPE_video), SPA_FORMAT_mediaSubtype, SPA_POD_Id(SPA_MEDIA_SUBTYPE_raw),
            SPA_FORMAT_VIDEO_format, SPA_POD_Id(formats[i]));
    }
    if (pw_stream_connect(r->stream, PW_DIRECTION_INPUT, PW_ID_ANY, PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS, params, n) < 0) {
        snprintf(error, size, "Cannot connect to Spout2PW video stream"); goto fail;
    }
    r->gone = 0;
    return r;
fail:
    vsm_pw_close(r); return NULL;
}
int vsm_pw_next(void *handle, int timeout_ms, const uint8_t **pixels, uint32_t *width, uint32_t *height,
                int64_t *acquired, char *error, size_t size) {
    struct receiver *r = handle;
    r->fresh = 0;
    if (pw_loop_iterate(pw_main_loop_get_loop(r->loop), timeout_ms) < 0)
        snprintf(r->error, sizeof(r->error), "PipeWire event loop failed");
    if (r->gone || r->error[0]) {
        snprintf(error, size, "%s", r->error[0] ? r->error : "Spout映像送信元が終了しました"); return -1;
    }
    if (!r->fresh) return 0;
    *pixels = r->pixels; *width = r->format.size.width; *height = r->format.size.height; *acquired = r->acquired;
    return 1;
}
