/* Bounded, streaming media decode for the native player. SPDX-License-Identifier: MIT */
#include "codec_policy.h"
#include <libswresample/swresample.h>
#include <libavutil/imgutils.h>
#include <libavutil/opt.h>
#include <stdlib.h>
#include <math.h>

typedef struct {
    AVFormatContext *format;
    AVCodecContext *codec;
    AVPacket *packet;
    AVFrame *frame;
    SwrContext *resample;
    struct SwsContext *scale;
    int stream, audio, drained;
    uint8_t *bytes;
    unsigned capacity;
    double duration;
} VsmDecoder;

static int failure(int result, char *error, size_t size) {
    if (result < 0) av_strerror(result, error, size);
    return result;
}
void vsm_decoder_close(VsmDecoder *d) {
    if (!d) return;
    avformat_close_input(&d->format);
    avcodec_free_context(&d->codec);
    av_packet_free(&d->packet);
    av_frame_free(&d->frame);
    swr_free(&d->resample);
    sws_freeContext(d->scale);
    av_free(d->bytes);
    free(d);
}
static int select_stream(AVFormatContext *format, int audio, uint32_t audio_track_id, const AVCodec **codec) {
    int wanted = -1;
    if (audio_track_id) {
        for (unsigned i = 0; i < format->nb_streams; i++) {
            const AVStream *stream = format->streams[i];
            if (stream->codecpar->codec_type == AVMEDIA_TYPE_AUDIO && (uint32_t)stream->id == audio_track_id) {
                wanted = (int)i;
                break;
            }
        }
        if (wanted < 0) return AVERROR_STREAM_NOT_FOUND;
    }
    return av_find_best_stream(format, audio ? AVMEDIA_TYPE_AUDIO : AVMEDIA_TYPE_VIDEO, wanted, -1, codec, 0);
}
VsmDecoder *vsm_decoder_open(const char *path, int audio, uint32_t audio_track_id, double *duration, char *error, size_t size) {
    if (vsm_codec_policy(error, size) < 0) return NULL;
    if (strcmp(swresample_license(), "LGPL version 2.1 or later")) {
        snprintf(error, size, "Playback needs the isolated LGPL swresample library");
        return NULL;
    }
    VsmDecoder *d = calloc(1, sizeof(*d));
    if (!d) return NULL;
    d->audio = audio;
    int r = avformat_open_input(&d->format, path, NULL, NULL);
    if (r >= 0) r = avformat_find_stream_info(d->format, NULL);
    const AVCodec *codec = NULL;
    if (r >= 0) r = select_stream(d->format, audio, audio_track_id, &codec);
    if (r >= 0) {
        d->stream = r;
        for (unsigned i = 0; i < d->format->nb_streams; i++) {
            if (i != (unsigned)d->stream) d->format->streams[i]->discard = AVDISCARD_ALL;
        }
        d->codec = avcodec_alloc_context3(codec);
        r = d->codec ? avcodec_parameters_to_context(d->codec, d->format->streams[d->stream]->codecpar) : AVERROR(ENOMEM);
    }
    if (r >= 0) {
        d->codec->pkt_timebase = d->format->streams[d->stream]->time_base;
        r = avcodec_open2(d->codec, codec, NULL);
    }
    if (r >= 0 && audio) {
        AVChannelLayout stereo = AV_CHANNEL_LAYOUT_STEREO;
        r = swr_alloc_set_opts2(&d->resample, &stereo, AV_SAMPLE_FMT_FLT, 48000,
            &d->codec->ch_layout, d->codec->sample_fmt, d->codec->sample_rate, 0, NULL);
        if (r >= 0) r = swr_init(d->resample);
    }
    if (r < 0) { failure(r, error, size); vsm_decoder_close(d); return NULL; }
    d->frame = av_frame_alloc();
    d->packet = av_packet_alloc();
    if (!d->frame || !d->packet) { vsm_decoder_close(d); return NULL; }
    AVStream *stream = d->format->streams[d->stream];
    d->duration = stream->duration != AV_NOPTS_VALUE ? stream->duration * av_q2d(stream->time_base)
        : d->format->duration != AV_NOPTS_VALUE ? d->format->duration / (double)AV_TIME_BASE : 0;
    *duration = d->duration;
    return d;
}
int vsm_decoder_seek(VsmDecoder *d, double seconds, char *error, size_t size) {
    AVStream *s = d->format->streams[d->stream];
    int64_t target = seconds / av_q2d(s->time_base);
    if (d->format->start_time != AV_NOPTS_VALUE) target += d->format->start_time / (double)AV_TIME_BASE / av_q2d(s->time_base);
    int r = av_seek_frame(d->format, d->stream, target, AVSEEK_FLAG_BACKWARD);
    if (r < 0) return failure(r, error, size);
    avcodec_flush_buffers(d->codec);
    if (d->resample) { swr_close(d->resample); r = swr_init(d->resample); }
    av_packet_unref(d->packet);
    d->drained = 0;
    return failure(r, error, size);
}
/* 1 = frame, 0 = EOF, negative = error. Buffer belongs to the decoder. */
int vsm_decoder_next(VsmDecoder *d, const uint8_t **data, unsigned *length,
        int *width, int *height, double *time, char *error, size_t size) {
    int r;
    for (;;) {
        r = avcodec_receive_frame(d->codec, d->frame);
        if (r >= 0) break;
        if (r == AVERROR_EOF) return 0;
        if (r != AVERROR(EAGAIN)) return failure(r, error, size);
        if (d->drained) return 0;
        do {
            r = av_read_frame(d->format, d->packet);
            if (r < 0) {
                if (r != AVERROR_EOF) return failure(r, error, size);
                d->drained = 1;
                r = avcodec_send_packet(d->codec, NULL);
                break;
            }
            if (d->packet->stream_index == d->stream) {
                r = avcodec_send_packet(d->codec, d->packet);
                av_packet_unref(d->packet);
                break;
            }
            av_packet_unref(d->packet);
        } while (1);
        if (r < 0 && r != AVERROR_EOF) return failure(r, error, size);
    }
    AVFrame *f = d->frame;
    AVStream *stream = d->format->streams[d->stream];
    double origin = d->format->start_time == AV_NOPTS_VALUE ? 0 : d->format->start_time / (double)AV_TIME_BASE;
    *time = f->best_effort_timestamp == AV_NOPTS_VALUE ? 0 : f->best_effort_timestamp * av_q2d(stream->time_base) - origin;
    if (d->audio) {
        int frames = swr_get_out_samples(d->resample, f->nb_samples);
        if (frames < 0 || frames > 480000) { av_frame_unref(f); return AVERROR_INVALIDDATA; }
        av_fast_malloc(&d->bytes, &d->capacity, (size_t)frames * 2 * sizeof(float));
        if (!d->bytes) return AVERROR(ENOMEM);
        r = swr_convert(d->resample, &d->bytes, frames, (const uint8_t **)f->extended_data, f->nb_samples);
        if (r < 0) { av_frame_unref(f); return failure(r, error, size); }
        *length = r * 2 * sizeof(float);
        *width = *height = 0;
    } else {
        if (f->width <= 0 || f->height <= 0 || f->width > 16384 || f->height > 16384) {
            av_frame_unref(f); return AVERROR_INVALIDDATA;
        }
        double factor = fmin(1., 960. / fmax(f->width, f->height));
        *width = (int)fmax(1., f->width * factor); *height = (int)fmax(1., f->height * factor);
        size_t bytes = (size_t)*width * *height * 4;
        av_fast_malloc(&d->bytes, &d->capacity, bytes);
        if (!d->bytes) return AVERROR(ENOMEM);
        d->scale = sws_getCachedContext(d->scale, f->width, f->height, f->format,
            *width, *height, AV_PIX_FMT_BGRA, SWS_BILINEAR, NULL, NULL, NULL);
        if (!d->scale) return AVERROR(ENOMEM);
        uint8_t *out[4] = { d->bytes, NULL, NULL, NULL };
        int stride[4] = { *width * 4, 0, 0, 0 };
        r = sws_scale(d->scale, (const uint8_t * const *)f->data, f->linesize, 0, f->height, out, stride);
        if (r < 0) { av_frame_unref(f); return failure(r, error, size); }
        *length = bytes;
    }
    av_frame_unref(f);
    *data = d->bytes;
    return 1;
}
