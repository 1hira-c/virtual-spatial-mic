/* PipeWire float32 stereo capture/playback at 48 kHz. SPDX-License-Identifier: MIT */
#include <pipewire/pipewire.h>
#include <spa/param/audio/format-utils.h>
#include <spa/buffer/meta.h>
#include <errno.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <strings.h>
#include <time.h>

struct game_node { uint32_t id; struct game_node *next; };
struct game_port {
    uint32_t id, node;
    int input;
    char channel[16];
    struct game_port *next;
};
struct game_link {
    uint32_t output, input;
    struct pw_proxy *proxy;
    struct spa_hook hook;
    struct audio *audio;
    struct game_link *next;
};
struct audio {
    struct pw_main_loop *loop;
    struct pw_stream *stream;
    float *samples;
    uint32_t frames, flags;
    int64_t at;
    int output, fresh, trace_count;
    void (*render)(void *, float *, uint32_t, int64_t);
    void *render_data;
    void (*capture)(void *, const float *, uint32_t, int64_t);
    void *capture_data;
    char error[512];
    struct pw_registry *registry;
    struct spa_hook registry_hook;
    struct game_node *game_nodes;
    struct game_port *ports;
    struct game_link *links;
    char *game_prefix;
    int game;
    int64_t game_end;
    uint64_t game_max_clock_correction;
};
static pthread_once_t initialized = PTHREAD_ONCE_INIT;
static void initialize(void) { pw_init(NULL, NULL); }
static int64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (int64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}
// Inspect only playback nodes owned by VRChat. An optional node-name prefix
// selects explicit diagnostic fixtures so they cannot record a running VRChat.
int vsm_audio_game_matches(const char *media, const char *binary, const char *name,
                           const char *node, const char *prefix) {
    const char *base = strrchr(binary, '/');
    base = base ? base + 1 : binary;
    if (strcmp(media, "Stream/Output/Audio") != 0) return 0;
    if (prefix && *prefix) return strncmp(node, prefix, strlen(prefix)) == 0;
    return strcasecmp(base, "VRChat.exe") == 0 || strcasecmp(name, "VRChat") == 0 || strcasecmp(name, "VRChat.exe") == 0;
}
static const char *property(const struct spa_dict *props, const char *key) {
    const char *value = props ? spa_dict_lookup(props, key) : NULL;
    return value ? value : "";
}
static int game_node(struct audio *a, uint32_t id) {
    for (struct game_node *n = a->game_nodes; n; n = n->next) if (n->id == id) return 1;
    return 0;
}
static void game_global(void *data, uint32_t id, uint32_t permissions, const char *type,
                         uint32_t version, const struct spa_dict *props) {
    (void)permissions; (void)version;
    struct audio *a = data;
    if (strcmp(type, PW_TYPE_INTERFACE_Node) == 0 &&
        vsm_audio_game_matches(property(props, PW_KEY_MEDIA_CLASS), property(props, PW_KEY_APP_PROCESS_BINARY),
            property(props, PW_KEY_APP_NAME), property(props, PW_KEY_NODE_NAME), a->game_prefix)) {
        struct game_node *n = calloc(1, sizeof(*n));
        if (!n) { snprintf(a->error, sizeof(a->error), "Out of memory"); return; }
        n->id = id; n->next = a->game_nodes; a->game_nodes = n;
    } else if (strcmp(type, PW_TYPE_INTERFACE_Port) == 0) {
        struct game_port *p = calloc(1, sizeof(*p));
        if (!p) { snprintf(a->error, sizeof(a->error), "Out of memory"); return; }
        p->id = id; p->node = (uint32_t)strtoul(property(props, PW_KEY_NODE_ID), NULL, 10);
        p->input = strcmp(property(props, PW_KEY_PORT_DIRECTION), "in") == 0;
        snprintf(p->channel, sizeof(p->channel), "%s", property(props, "audio.channel"));
        p->next = a->ports; a->ports = p;
    }
}
static void game_remove(void *data, uint32_t id) {
    struct audio *a = data;
    struct game_node **node = &a->game_nodes;
    while (*node) {
        struct game_node *n = *node;
        if (n->id == id) { *node = n->next; free(n); break; }
        node = &n->next;
    }
    struct game_port **port = &a->ports;
    while (*port) {
        struct game_port *p = *port;
        if (p->id == id || p->node == id) { *port = p->next; free(p); }
        else port = &p->next;
    }
}
static const struct pw_registry_events game_registry_events = {
    PW_VERSION_REGISTRY_EVENTS, .global = game_global, .global_remove = game_remove,
};
static void game_link_destroy(void *data) {
    struct game_link *link = data;
    spa_hook_remove(&link->hook);
    link->proxy = NULL;
}
static void game_link_removed(void *data) {
    struct game_link *link = data;
    if (link->proxy) pw_proxy_destroy(link->proxy);
}
static void game_link_error(void *data, int seq, int res, const char *message) {
    (void)seq;
    struct game_link *link = data;
    // A playback stream may disappear between registry delivery and linking.
    // Reconcile again after the queued registry removals have been dispatched.
    if (res != -ENOENT)
        snprintf(link->audio->error, sizeof(link->audio->error), "VRChat recording audio link: %s", message ? message : "error");
    game_link_removed(link);
}
static const struct pw_proxy_events game_link_events = {
    PW_VERSION_PROXY_EVENTS, .destroy = game_link_destroy, .removed = game_link_removed, .error = game_link_error,
};
static struct game_port *port_by_id(struct audio *a, uint32_t id) {
    for (struct game_port *p = a->ports; p; p = p->next) if (p->id == id) return p;
    return NULL;
}
static int route_channel(const char *source, const char *target) {
    if (strcmp(source, target) == 0) return 1;
    if (strcmp(source, "MONO") == 0 || strcmp(source, "FC") == 0 || strcmp(source, "LFE") == 0)
        return strcmp(target, "FL") == 0 || strcmp(target, "FR") == 0;
    if (strcmp(target, "FL") == 0) return strcmp(source, "RL") == 0 || strcmp(source, "SL") == 0;
    if (strcmp(target, "FR") == 0) return strcmp(source, "RR") == 0 || strcmp(source, "SR") == 0;
    return 0;
}
static void game_reconcile(struct audio *a) {
    uint32_t receiver = pw_stream_get_node_id(a->stream);
    struct game_link **cursor = &a->links;
    while (*cursor) {
        struct game_link *link = *cursor;
        struct game_port *source = port_by_id(a, link->output), *target = port_by_id(a, link->input);
        if (!link->proxy || !source || !target || !game_node(a, source->node)) {
            *cursor = link->next;
            if (link->proxy) pw_proxy_destroy(link->proxy);
            free(link);
        } else cursor = &link->next;
    }
    // Multiple links into a capture port are summed by PipeWire's audio
    // adapter in the same graph cycle. Existing speaker links remain intact.
    for (struct game_port *source = a->ports; source; source = source->next) {
        if (source->input || !game_node(a, source->node)) continue;
        for (struct game_port *target = a->ports; target; target = target->next) {
            if (!target->input || target->node != receiver || !route_channel(source->channel, target->channel)) continue;
            int found = 0;
            for (struct game_link *l = a->links; l; l = l->next)
                if (l->output == source->id && l->input == target->id) { found = 1; break; }
            if (found) continue;
            struct game_link *link = calloc(1, sizeof(*link));
            struct pw_properties *props = pw_properties_new(NULL, NULL);
            if (!link || !props) {
                free(link); if (props) pw_properties_free(props);
                snprintf(a->error, sizeof(a->error), "Out of memory"); return;
            }
            pw_properties_setf(props, PW_KEY_LINK_OUTPUT_NODE, "%u", source->node);
            pw_properties_setf(props, PW_KEY_LINK_OUTPUT_PORT, "%u", source->id);
            pw_properties_setf(props, PW_KEY_LINK_INPUT_NODE, "%u", receiver);
            pw_properties_setf(props, PW_KEY_LINK_INPUT_PORT, "%u", target->id);
            pw_properties_set(props, PW_KEY_OBJECT_LINGER, "false");
            link->output = source->id; link->input = target->id; link->audio = a;
            link->proxy = pw_core_create_object(pw_stream_get_core(a->stream), "link-factory",
                PW_TYPE_INTERFACE_Link, PW_VERSION_LINK, &props->dict, 0);
            pw_properties_free(props);
            if (!link->proxy) {
                free(link); snprintf(a->error, sizeof(a->error), "Cannot link VRChat recording audio"); return;
            }
            pw_proxy_add_listener(link->proxy, &link->hook, &game_link_events, link);
            link->next = a->links; a->links = link;
        }
    }
}
uint32_t vsm_audio_game_streams(void *handle) {
    struct audio *a = handle;
    uint32_t count = 0;
    for (struct game_node *node = a->game_nodes; node; node = node->next) {
        for (struct game_link *link = a->links; link; link = link->next) {
            struct game_port *port = port_by_id(a, link->output);
            if (link->proxy && port && port->node == node->id) { count++; break; }
        }
    }
    return count;
}
int vsm_audio_game_ready(void *handle) {
    struct audio *a = handle;
    enum pw_stream_state state = pw_stream_get_state(a->stream, NULL);
    return state == PW_STREAM_STATE_PAUSED || state == PW_STREAM_STATE_STREAMING;
}
uint64_t vsm_audio_game_clock_correction(void *handle) {
    return ((struct audio *)handle)->game_max_clock_correction;
}
static int64_t buffer_time(struct audio *a, uint32_t frames) {
    struct pw_time time = {0};
    if (pw_stream_get_time_n(a->stream, &time, sizeof(time)) >= 0 && time.rate.denom && time.now > 0) {
        int64_t latency = time.delay * (int64_t)time.rate.num * 1000000000 / time.rate.denom;
        int64_t buffered = (time.buffered + time.queued) * 1000000000 / 48000;
        if (a->output && getenv("VSM_PIPEWIRE_TRACE") && a->trace_count++ < 12)
            fprintf(stderr, "VSM PipeWire output: frames=%u now=%lld graph=%lld delay=%lld queued=%llu buffered=%llu presentation=%lld\n",
                frames, (long long)now_ns(), (long long)time.now, (long long)latency,
                (unsigned long long)time.queued, (unsigned long long)time.buffered, (long long)(time.now + latency + buffered));
        return a->output ? time.now + latency + buffered
                         : time.now - latency - buffered - (int64_t)frames * 1000000000 / 48000;
    }
    a->flags |= 4; // Same timestamp-invalid flag used by the capture engine.
    return now_ns() - (a->output ? 0 : (int64_t)frames * 1000000000 / 48000);
}
static void process_buffer(struct audio *a, struct pw_buffer *buffer) {
    if (!buffer->buffer->n_datas) { pw_stream_queue_buffer(a->stream, buffer); return; }
    struct spa_data *d = &buffer->buffer->datas[0];
    if (!d->data || !d->chunk) { pw_stream_queue_buffer(a->stream, buffer); return; }
    if (a->output) {
        uint32_t frames = buffer->requested ? buffer->requested : 480;
        if (frames > d->maxsize / 8) frames = d->maxsize / 8;
        a->frames = frames;
        a->flags = 0;
        a->at = buffer_time(a, frames);
        if (a->render) {
            a->render(a->render_data, d->data, frames, a->at);
        } else memset(d->data, 0, frames * 8);
        d->chunk->offset = 0; d->chunk->stride = 8; d->chunk->size = frames * 8;
        buffer->size = frames;
        pw_stream_queue_buffer(a->stream, buffer);
    } else {
        uint32_t offset = d->chunk->offset;
        uint32_t bytes = d->chunk->size;
        if (offset > d->maxsize || bytes > d->maxsize - offset || offset % sizeof(float) ||
            bytes % 8 || bytes > 48000 * 8) {
            snprintf(a->error, sizeof(a->error), "Invalid PipeWire audio buffer");
        } else if (bytes) {
            uint32_t flags = a->fresh ? 1 : 0;
            struct spa_meta_header *header = spa_buffer_find_meta_data(buffer->buffer, SPA_META_Header, sizeof(*header));
            if (header && header->flags & SPA_META_HEADER_FLAG_DISCONT) flags |= 1;
            if (header && header->flags & SPA_META_HEADER_FLAG_CORRUPTED) flags |= 1;
            a->frames = bytes / 8; a->flags = flags;
            a->at = buffer_time(a, a->frames);
            // Header PTS is the first sample's source time if supplied by the
            // producer. Reject foreign/invalid clock domains rather than guess.
            // A game mix has several producers. Its adapter's graph clock is
            // the common capture timeline; a producer header can jump when
            // another stream is connected or removed.
            if (!a->game && header && header->pts > 0 && llabs(header->pts - now_ns()) < 3000000000LL) {
                a->at = header->pts; a->flags &= ~4u;
            }
            if (a->game) {
                // Relinking can deliver another buffer before pw_time advances.
                // This single mixed PCM stream has no overlapping samples:
                // retain its sample cursor across those graph transitions.
                if (a->at < a->game_end) {
                    uint64_t correction = (uint64_t)(a->game_end - a->at);
                    if (correction > a->game_max_clock_correction) a->game_max_clock_correction = correction;
                    a->at = a->game_end;
                }
                a->game_end = a->at + (int64_t)a->frames * 1000000000 / 48000;
            }
            if (a->capture) {
                a->capture(a->capture_data, (const float *)((uint8_t *)d->data + offset), a->frames, a->at);
            } else {
                memcpy(a->samples, (uint8_t *)d->data + offset, bytes);
                a->fresh = 1;
            }
        }
        pw_stream_queue_buffer(a->stream, buffer);
    }
}
static void process(void *data) {
    struct audio *a = data;
    struct pw_buffer *buffer;
    while ((buffer = pw_stream_dequeue_buffer(a->stream)) != NULL) {
        process_buffer(a, buffer);
        // Deliver every game-audio block before dispatching the next graph
        // event. A single "latest" slot would drop blocks on a busy mainloop.
        if (!a->capture) break;
    }
}
static void state_changed(void *data, enum pw_stream_state old, enum pw_stream_state state, const char *error) {
    struct audio *a = data;
    if (state == PW_STREAM_STATE_ERROR || (state == PW_STREAM_STATE_UNCONNECTED && old > PW_STREAM_STATE_UNCONNECTED))
        snprintf(a->error, sizeof(a->error), "PipeWire audio: %s", error ? error : "device disconnected");
}
static void param_changed(void *data, uint32_t id, const struct spa_pod *param) {
    struct audio *a = data;
    if (!param || id != SPA_PARAM_Format) return;
    struct spa_audio_info_raw info = {0};
    if (spa_format_audio_raw_parse(param, &info) < 0 || info.format != SPA_AUDIO_FORMAT_F32_LE || info.channels != 2 || info.rate != 48000)
        snprintf(a->error, sizeof(a->error), "PipeWire did not negotiate 48 kHz stereo float32");
    else {
        // A graph quantum may grow after connection. The default stream buffer
        // can be smaller than pw_buffer.requested, which would truncate every
        // output cycle. Negotiate room for the supported maximum quantum.
        uint8_t bytes[512];
        struct spa_pod_builder builder = SPA_POD_BUILDER_INIT(bytes, sizeof(bytes));
        const struct spa_pod *buffers = spa_pod_builder_add_object(&builder, SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers,
            SPA_PARAM_BUFFERS_buffers, SPA_POD_CHOICE_RANGE_Int(8, 2, 16),
            SPA_PARAM_BUFFERS_blocks, SPA_POD_Int(1),
            SPA_PARAM_BUFFERS_size, SPA_POD_CHOICE_RANGE_Int(8192 * 8, 8192 * 8, 48000 * 8),
            SPA_PARAM_BUFFERS_stride, SPA_POD_Int(8));
        pw_stream_update_params(a->stream, &buffers, 1);
    }
}
static const struct pw_stream_events events = {
    PW_VERSION_STREAM_EVENTS, .state_changed = state_changed, .param_changed = param_changed, .process = process,
};
enum audio_stream {
    AUDIO_MICROPHONE = 0,
    AUDIO_MONITOR = 1,
    AUDIO_LIBRARY_PLAYBACK = 2,
    AUDIO_GAME_CAPTURE = 3,
};
void vsm_audio_close(void *handle) {
    struct audio *a = handle;
    if (!a) return;
    while (a->links) {
        struct game_link *link = a->links; a->links = link->next;
        if (link->proxy) pw_proxy_destroy(link->proxy);
        free(link);
    }
    if (a->registry) pw_proxy_destroy((struct pw_proxy *)a->registry);
    while (a->game_nodes) { struct game_node *n = a->game_nodes; a->game_nodes = n->next; free(n); }
    while (a->ports) { struct game_port *p = a->ports; a->ports = p->next; free(p); }
    free(a->game_prefix);
    if (a->stream) pw_stream_destroy(a->stream);
    if (a->loop) pw_main_loop_destroy(a->loop);
    free(a->samples); free(a);
}
void *vsm_audio_open(const char *target, int stream, char *error, size_t size) {
    pthread_once(&initialized, initialize);
    struct audio *a = calloc(1, sizeof(*a));
    if (!a) { snprintf(error, size, "Out of memory"); return NULL; }
    bool library = stream == AUDIO_LIBRARY_PLAYBACK;
    a->output = stream == AUDIO_MONITOR || library;
    a->game = stream == AUDIO_GAME_CAPTURE;
    if (a->game) {
        a->game_prefix = strdup(target);
        if (!a->game_prefix) goto fail;
    }
    a->samples = calloc(48000, 8);
    a->loop = pw_main_loop_new(NULL);
    if (!a->samples || !a->loop) goto fail;
    const char *stream_name = library ? "VSM Library Playback" : "Virtual Spatial Mic";
    const char *node_name = library ? "vsm.library-playback" : a->output ? "vsm.monitor" :
        a->game ? "vsm.game-audio" : "vsm.microphone";
    struct pw_properties *props = pw_properties_new(PW_KEY_MEDIA_TYPE, "Audio",
        PW_KEY_MEDIA_CATEGORY, a->output ? "Playback" : "Capture", PW_KEY_MEDIA_ROLE, "Production",
        PW_KEY_NODE_NAME, node_name,
        PW_KEY_NODE_LATENCY, "480/48000", PW_KEY_NODE_DONT_RECONNECT, "true", "node.dont-fallback", "true", NULL);
    if (library) {
        // Session managers restore volume, mute, and routing per stream
        // identity. Monitoring and library playback have independent controls.
        pw_properties_set(props, PW_KEY_APP_ID, "net.1hira.virtual-spatial-mic.library");
        pw_properties_set(props, PW_KEY_APP_NAME, stream_name);
    }
    if (a->game) {
        // Registry links select every matching playback node by its exact
        // port IDs, including streams with duplicate node.name values.
        pw_properties_set(props, PW_KEY_NODE_AUTOCONNECT, "false");
        pw_properties_set(props, "node.linger", "true");
    } else {
        if (*target && strcmp(target, "default")) pw_properties_set(props, PW_KEY_TARGET_OBJECT, target);
    }
    a->stream = pw_stream_new_simple(pw_main_loop_get_loop(a->loop), stream_name, props, &events, a);
    if (!a->stream) goto fail;
    uint8_t bytes[1024]; struct spa_pod_builder builder = SPA_POD_BUILDER_INIT(bytes, sizeof(bytes));
    struct spa_audio_info_raw info = {.format = SPA_AUDIO_FORMAT_F32_LE, .rate = 48000, .channels = 2,
        .position = { SPA_AUDIO_CHANNEL_FL, SPA_AUDIO_CHANNEL_FR }};
    const struct spa_pod *param = spa_format_audio_raw_build(&builder, SPA_PARAM_EnumFormat, &info);
    if (pw_stream_connect(a->stream, a->output ? PW_DIRECTION_OUTPUT : PW_DIRECTION_INPUT, PW_ID_ANY,
        (a->game ? 0 : PW_STREAM_FLAG_AUTOCONNECT) | PW_STREAM_FLAG_MAP_BUFFERS, &param, 1) < 0) goto fail;
    if (a->game) {
        a->registry = pw_core_get_registry(pw_stream_get_core(a->stream), PW_VERSION_REGISTRY, 0);
        if (!a->registry) goto fail;
        pw_registry_add_listener(a->registry, &a->registry_hook, &game_registry_events, a);
    }
    return a;
fail:
    snprintf(error, size, "Cannot connect to PipeWire audio"); vsm_audio_close(a); return NULL;
}
int vsm_audio_next(void *handle, const float **samples, uint32_t *frames, int64_t *at, uint32_t *flags, char *error, size_t size) {
    struct audio *a = handle;
    a->fresh = 0;
    if (pw_loop_iterate(pw_main_loop_get_loop(a->loop), 20) < 0)
        snprintf(a->error, sizeof(a->error), "PipeWire audio loop failed");
    if (a->game) game_reconcile(a);
    if (a->error[0]) { snprintf(error, size, "%s", a->error); return -1; }
    if (!a->fresh) return 0;
    *samples = a->samples; *frames = a->frames; *at = a->at; *flags = a->flags;
    return 1;
}
void vsm_audio_set_render(void *handle, void (*render)(void *, float *, uint32_t, int64_t), void *data) {
    struct audio *a = handle;
    a->render = render; a->render_data = data;
}
void vsm_audio_set_capture(void *handle, void (*capture)(void *, const float *, uint32_t, int64_t), void *data) {
    struct audio *a = handle;
    a->capture = capture; a->capture_data = data;
}
