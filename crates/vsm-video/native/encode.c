/* Native H.264/AAC MP4 writer. Uses isolated LGPL FFmpeg; see docs/linux.md.
 * SPDX-License-Identifier: MIT */
#include "video.h"
#include "codec_policy.h"
#include <libavutil/audio_fifo.h>
#include <libavutil/hwcontext.h>
#include <libavutil/opt.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#include <xf86drm.h>
#include <amdgpu_drm.h>

struct encoder {
    AVFormatContext *file;
    AVCodecContext *video, *audio;
    AVStream *vs, *as;
    AVFrame *vf, *af, *upload;
    AVAudioFifo *fifo;
    struct SwsContext *scale;
    int64_t audio_pts;
    int header, finished;
    int vaapi;
    char name[128], adapter[256], fallback[2048];
};
static int failure(int result, char *error, size_t size) {
    if (result >= 0) return result;
    char reason[AV_ERROR_MAX_STRING_SIZE];
    av_strerror(result, reason, sizeof(reason));
    snprintf(error, size, "FFmpeg: %s", reason);
    return result;
}
void vsm_av_close(void *handle) {
    struct encoder *e = handle;
    if (!e) return;
    av_frame_free(&e->vf); av_frame_free(&e->af); av_frame_free(&e->upload);
    avcodec_free_context(&e->video); avcodec_free_context(&e->audio);
    if (e->fifo) av_audio_fifo_free(e->fifo);
    sws_freeContext(e->scale);
    if (e->file) {
        if (e->file->pb) avio_closep(&e->file->pb);
        avformat_free_context(e->file);
    }
    free(e);
}
const char *vsm_av_encoder_name(void *handle) { return ((struct encoder *)handle)->name; }
const char *vsm_av_encoder_adapter(void *handle) { return ((struct encoder *)handle)->adapter; }
const char *vsm_av_encoder_fallback(void *handle) { return ((struct encoder *)handle)->fallback; }

static int integrated_amd(const char *path) {
    int fd = open(path, O_RDWR | O_CLOEXEC);
    if (fd < 0) return 0;
    drmVersionPtr version = drmGetVersion(fd);
    int integrated = 0;
    if (version && version->name && strcmp(version->name, "amdgpu") == 0) {
        struct drm_amdgpu_info_device device = {0};
        struct drm_amdgpu_info request = {0};
        request.query = AMDGPU_INFO_DEV_INFO;
        request.return_pointer = (uintptr_t)&device;
        request.return_size = sizeof(device);
        if (drmIoctl(fd, DRM_IOCTL_AMDGPU_INFO, &request) == 0)
            integrated = (device.ids_flags & AMDGPU_IDS_FLAGS_FUSION) != 0;
    }
    if (version) drmFreeVersion(version);
    close(fd);
    return integrated;
}

static void attempt_error(struct encoder *e, const char *codec, const char *device, int result) {
    char reason[AV_ERROR_MAX_STRING_SIZE];
    av_strerror(result, reason, sizeof(reason));
    size_t used = strlen(e->fallback);
    snprintf(e->fallback + used, sizeof(e->fallback) - used, "%s%s%s%s: %s",
             used ? "; " : "", codec, device ? " at " : "", device ? device : "", reason);
}
static int open_video(struct encoder *e, const char *name, const char *device,
                      uint32_t width, uint32_t height, uint32_t fps, uint32_t bitrate) {
    avcodec_free_context(&e->video);
    const AVCodec *codec = avcodec_find_encoder_by_name(name);
    if (!codec) return AVERROR_ENCODER_NOT_FOUND;
    AVCodecContext *v = e->video = avcodec_alloc_context3(codec);
    if (!v) return AVERROR(ENOMEM);
    e->vaapi = strcmp(name, "h264_vaapi") == 0;
    v->width = width; v->height = height;
    v->pix_fmt = e->vaapi ? AV_PIX_FMT_VAAPI :
        strcmp(name, "h264_nvenc") == 0 ? AV_PIX_FMT_NV12 : AV_PIX_FMT_YUV420P;
    v->time_base = (AVRational){1, 10000000};
    v->framerate = (AVRational){fps, 1};
    v->bit_rate = bitrate; v->gop_size = fps * 2; v->max_b_frames = 0;
    v->color_range = AVCOL_RANGE_MPEG; v->colorspace = AVCOL_SPC_BT709;
    v->color_primaries = AVCOL_PRI_BT709; v->color_trc = AVCOL_TRC_BT709;
    if (e->file->oformat->flags & AVFMT_GLOBALHEADER) v->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
    if (e->vaapi) {
        // Keep only one hardware submission in flight. This also reduces the
        // latency and memory pressure of a concurrent game/preview workload.
        int option = av_opt_set_int(v->priv_data, "async_depth", 1, 0);
        if (option < 0) return option;
        AVBufferRef *gpu = NULL;
        int result = av_hwdevice_ctx_create(&gpu, AV_HWDEVICE_TYPE_VAAPI, device, NULL, 0);
        if (result < 0) return result;
        v->hw_frames_ctx = av_hwframe_ctx_alloc(gpu);
        av_buffer_unref(&gpu);
        if (!v->hw_frames_ctx) return AVERROR(ENOMEM);
        AVHWFramesContext *frames = (AVHWFramesContext *)v->hw_frames_ctx->data;
        frames->format = AV_PIX_FMT_VAAPI; frames->sw_format = AV_PIX_FMT_NV12;
        frames->width = width; frames->height = height; frames->initial_pool_size = 8;
        result = av_hwframe_ctx_init(v->hw_frames_ctx);
        if (result < 0) return result;
    } else if (strcmp(name, "h264_nvenc") == 0) {
        av_opt_set(v->priv_data, "preset", "p4", 0);
        av_opt_set(v->priv_data, "tune", "ull", 0);
    }
    int result = avcodec_open2(v, codec, NULL);
    if (result >= 0) {
        snprintf(e->name, sizeof(e->name), "%s (%s)", name, e->vaapi || strcmp(name, "h264_nvenc") == 0 ? "hardware" : "CPU");
        snprintf(e->adapter, sizeof(e->adapter), "%s", device ? device : "");
    }
    return result;
}
static int select_video(struct encoder *e, uint32_t width, uint32_t height, uint32_t fps, uint32_t bitrate,
                        char *error, size_t size) {
    const char *mode = getenv("VSM_VIDEO_ENCODER");
    if (!mode || !*mode) mode = "auto";
    int automatic = strcmp(mode, "auto") == 0, result = AVERROR_ENCODER_NOT_FOUND;
    if (!automatic && strcmp(mode, "vaapi") && strcmp(mode, "nvenc") && strcmp(mode, "openh264")) {
        snprintf(error, size, "VSM_VIDEO_ENCODER must be auto, vaapi, nvenc or openh264"); return -1;
    }
    if (automatic || strcmp(mode, "vaapi") == 0) {
        const char *device = getenv("VSM_VAAPI_DEVICE");
        if (device && *device) {
            result = open_video(e, "h264_vaapi", device, width, height, fps, bitrate);
            if (result >= 0) { e->fallback[0] = 0; return 0; }
            attempt_error(e, "h264_vaapi", device, result);
        } else {
            // Offload video to an AMD integrated GPU before the discrete GPU
            // used by VRChat. Still try every device if initialization fails.
            struct dirent **nodes = NULL;
            int count = scandir("/dev/dri", &nodes, NULL, alphasort), selected = 0;
            int *integrated = count > 0 ? calloc(count, sizeof(int)) : NULL;
            if (count > 0 && !integrated) {
                for (int i = 0; i < count; i++) free(nodes[i]);
                free(nodes); return failure(AVERROR(ENOMEM), error, size);
            }
            for (int i = 0; i < count; i++) {
                char path[512]; snprintf(path, sizeof(path), "/dev/dri/%s", nodes[i]->d_name);
                if (strncmp(nodes[i]->d_name, "renderD", 7) == 0) integrated[i] = integrated_amd(path);
            }
            for (int pass = 1; pass >= 0 && !selected; pass--) {
                for (int i = 0; i < count && !selected; i++) {
                    if (strncmp(nodes[i]->d_name, "renderD", 7) != 0 || integrated[i] != pass) continue;
                    char path[512]; snprintf(path, sizeof(path), "/dev/dri/%s", nodes[i]->d_name);
                    result = open_video(e, "h264_vaapi", path, width, height, fps, bitrate);
                    if (result >= 0) selected = 1;
                    else attempt_error(e, "h264_vaapi", path, result);
                }
            }
            for (int i = 0; i < count; i++) free(nodes[i]);
            free(integrated);
            free(nodes);
            if (selected) { e->fallback[0] = 0; return 0; }
            if (count < 0) attempt_error(e, "VA-API render nodes", NULL, AVERROR(errno));
        }
    }
    if (automatic || strcmp(mode, "nvenc") == 0) {
        result = open_video(e, "h264_nvenc", NULL, width, height, fps, bitrate);
        if (result >= 0) { e->fallback[0] = 0; return 0; }
        attempt_error(e, "h264_nvenc", NULL, result);
    }
    if (automatic || strcmp(mode, "openh264") == 0) {
        if (!automatic) snprintf(e->fallback, sizeof(e->fallback), "Software encoder explicitly selected with VSM_VIDEO_ENCODER=openh264");
        result = open_video(e, "libopenh264", NULL, width, height, fps, bitrate);
        if (result >= 0) return 0;
        attempt_error(e, "libopenh264", NULL, result);
    }
    snprintf(error, size, "No usable H.264 encoder: %.1900s", e->fallback);
    return -1;
}
void *vsm_av_open(const char *path, uint32_t width, uint32_t height, uint32_t fps,
                  uint32_t bitrate, char *error, size_t size) {
    if (vsm_codec_policy(error, size) < 0) return NULL;
    struct encoder *e = calloc(1, sizeof(*e));
    if (!e) { snprintf(error, size, "Out of memory"); return NULL; }
    int result = avformat_alloc_output_context2(&e->file, NULL, width ? "mp4" : "ipod", path);
    if (result < 0) goto fail;
    if (width) {
        if (select_video(e, width, height, fps, bitrate, error, size) < 0) goto clean;
        e->vs = avformat_new_stream(e->file, NULL);
        if (!e->vs) { result = AVERROR(ENOMEM); goto fail; }
        e->vs->time_base = e->video->time_base;
        result = avcodec_parameters_from_context(e->vs->codecpar, e->video);
        if (result < 0) goto fail;
        e->vf = av_frame_alloc();
        if (!e->vf) { result = AVERROR(ENOMEM); goto fail; }
        e->vf->format = e->vaapi ? AV_PIX_FMT_NV12 : e->video->pix_fmt;
        e->vf->width = width; e->vf->height = height;
        result = av_frame_get_buffer(e->vf, 32);
        if (result < 0) goto fail;
        e->scale = sws_getContext(width, height, AV_PIX_FMT_BGRA, width, height,
                                 e->vf->format, SWS_FAST_BILINEAR, NULL, NULL, NULL);
        if (!e->scale) { result = AVERROR(ENOMEM); goto fail; }
        const int *matrix = sws_getCoefficients(SWS_CS_ITU709);
        sws_setColorspaceDetails(e->scale, matrix, 1, matrix, 0, 0, 1 << 16, 1 << 16);
        if (e->vaapi) {
            e->upload = av_frame_alloc();
            if (!e->upload) { result = AVERROR(ENOMEM); goto fail; }
        }
    }
    const AVCodec *aac = avcodec_find_encoder(AV_CODEC_ID_AAC);
    if (!aac) { result = AVERROR_ENCODER_NOT_FOUND; goto fail; }
    e->audio = avcodec_alloc_context3(aac);
    e->as = avformat_new_stream(e->file, NULL);
    if (!e->audio || !e->as) { result = AVERROR(ENOMEM); goto fail; }
    e->audio->sample_fmt = AV_SAMPLE_FMT_FLTP; e->audio->sample_rate = 48000;
    av_channel_layout_default(&e->audio->ch_layout, 2);
    e->audio->time_base = (AVRational){1, 48000}; e->audio->bit_rate = 192000;
    if (e->file->oformat->flags & AVFMT_GLOBALHEADER) e->audio->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
    result = avcodec_open2(e->audio, aac, NULL);
    if (result < 0) goto fail;
    e->as->time_base = e->audio->time_base;
    result = avcodec_parameters_from_context(e->as->codecpar, e->audio);
    if (result < 0) goto fail;
    av_dict_set(&e->as->metadata, "title", "VSM audio", 0);
    e->fifo = av_audio_fifo_alloc(AV_SAMPLE_FMT_FLTP, 2, e->audio->frame_size * 2);
    e->af = av_frame_alloc();
    if (!e->fifo || !e->af) { result = AVERROR(ENOMEM); goto fail; }
    e->af->format = AV_SAMPLE_FMT_FLTP; e->af->sample_rate = 48000;
    av_channel_layout_default(&e->af->ch_layout, 2);
    e->af->nb_samples = e->audio->frame_size;
    result = av_frame_get_buffer(e->af, 0);
    if (result < 0) goto fail;
    result = avio_open(&e->file->pb, path, AVIO_FLAG_WRITE);
    if (result < 0) goto fail;
    AVDictionary *options = NULL;
    av_dict_set(&options, "movflags", "+faststart", 0);
    result = avformat_write_header(e->file, &options);
    av_dict_free(&options);
    if (result < 0) goto fail;
    e->header = 1;
    return e;
fail:
    failure(result, error, size);
clean:
    vsm_av_close(e); return NULL;
}
static int packets(struct encoder *e, AVCodecContext *codec, AVStream *stream, int64_t duration) {
    AVPacket *packet = av_packet_alloc();
    if (!packet) return AVERROR(ENOMEM);
    int result;
    while ((result = avcodec_receive_packet(codec, packet)) >= 0) {
        if (packet->duration <= 0 && duration > 0) packet->duration = duration;
        av_packet_rescale_ts(packet, codec->time_base, stream->time_base);
        packet->stream_index = stream->index;
        result = av_interleaved_write_frame(e->file, packet);
        av_packet_unref(packet);
        if (result < 0) break;
    }
    av_packet_free(&packet);
    return result == AVERROR(EAGAIN) || result == AVERROR_EOF ? 0 : result;
}
int vsm_av_video(void *handle, const uint8_t *bgra, int64_t pts, int64_t duration, char *error, size_t size) {
    struct encoder *e = handle;
    int result = av_frame_make_writable(e->vf);
    if (result < 0) return failure(result, error, size);
    const uint8_t *src[] = {bgra}; int strides[] = {e->video->width * 4};
    result = sws_scale(e->scale, src, strides, 0, e->video->height, e->vf->data, e->vf->linesize);
    if (result < 0) return failure(result, error, size);
    e->vf->pts = pts; e->vf->duration = duration;
    e->vf->color_range = AVCOL_RANGE_MPEG; e->vf->colorspace = AVCOL_SPC_BT709;
    AVFrame *submitted = e->vf;
    if (e->vaapi) {
        av_frame_unref(e->upload);
        result = av_hwframe_get_buffer(e->video->hw_frames_ctx, e->upload, 0);
        if (result >= 0) result = av_hwframe_transfer_data(e->upload, e->vf, 0);
        if (result >= 0) result = av_frame_copy_props(e->upload, e->vf);
        if (result < 0) return failure(result, error, size);
        submitted = e->upload;
    }
    result = avcodec_send_frame(e->video, submitted);
    if (result >= 0) result = packets(e, e->video, e->vs, duration);
    return failure(result, error, size);
}
static int audio_frame(struct encoder *e, int frames) {
    int result = av_frame_make_writable(e->af);
    if (result < 0) return result;
    e->af->nb_samples = frames;
    if (av_audio_fifo_read(e->fifo, (void **)e->af->data, frames) != frames) return AVERROR(EIO);
    e->af->pts = e->audio_pts; e->audio_pts += frames;
    result = avcodec_send_frame(e->audio, e->af);
    return result < 0 ? result : packets(e, e->audio, e->as, 0);
}
int vsm_av_audio(void *handle, const float *samples, uint32_t frames, char *error, size_t size) {
    struct encoder *e = handle;
    // Bound temporary allocation independently of caller packet sizes.
    while (frames) {
        int count = frames > 1024 ? 1024 : (int)frames;
        float left[1024], right[1024];
        for (int i = 0; i < count; i++) { left[i] = samples[i * 2]; right[i] = samples[i * 2 + 1]; }
        void *planes[] = {left, right};
        int result = av_audio_fifo_write(e->fifo, planes, count);
        if (result != count) return failure(AVERROR(ENOMEM), error, size);
        frames -= count; samples += count * 2;
        while (av_audio_fifo_size(e->fifo) >= e->audio->frame_size) {
            result = audio_frame(e, e->audio->frame_size);
            if (result < 0) return failure(result, error, size);
        }
    }
    return 0;
}
int vsm_av_finish(void *handle, char *error, size_t size) {
    struct encoder *e = handle;
    if (e->finished) return 0;
    int result = 0;
    if (av_audio_fifo_size(e->fifo)) result = audio_frame(e, av_audio_fifo_size(e->fifo));
    if (result >= 0) result = avcodec_send_frame(e->audio, NULL);
    if (result >= 0) result = packets(e, e->audio, e->as, 0);
    if (result >= 0 && e->video) {
        result = avcodec_send_frame(e->video, NULL);
        if (result >= 0) result = packets(e, e->video, e->vs, 0);
    }
    if (result >= 0) result = av_write_trailer(e->file);
    e->finished = 1;
    return failure(result, error, size);
}
