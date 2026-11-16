/* VSM native Linux video boundary. SPDX-License-Identifier: MIT */
#pragma once
#include <stdint.h>
#include <stddef.h>

typedef void (*vsm_sender_cb)(void *, uint32_t, uint64_t, const char *);
int vsm_pw_list(void *, vsm_sender_cb, char *, size_t);
void *vsm_pw_open(uint64_t, char *, size_t);
int vsm_pw_next(void *, int, const uint8_t **, uint32_t *, uint32_t *, int64_t *, char *, size_t);
void vsm_pw_close(void *);

void *vsm_av_open(const char *, uint32_t, uint32_t, uint32_t, uint32_t, char *, size_t);
int vsm_av_video(void *, const uint8_t *, int64_t, int64_t, char *, size_t);
int vsm_av_audio(void *, const float *, uint32_t, char *, size_t);
int vsm_av_finish(void *, char *, size_t);
void vsm_av_close(void *);
const char *vsm_av_encoder_name(void *);
const char *vsm_av_encoder_adapter(void *);
const char *vsm_av_encoder_fallback(void *);
