/* Build-time dependency validation. SPDX-License-Identifier: MIT */
#include "codec_policy.h"
int main(void) {
    char error[512];
    if (vsm_codec_policy(error, sizeof(error)) < 0) {
        fprintf(stderr, "%s\n", error);
        return 1;
    }
    if (!avcodec_find_encoder_by_name("libopenh264") || !avcodec_find_encoder(AV_CODEC_ID_AAC)) {
        fprintf(stderr, "LGPL FFmpeg needs OpenH264 and AAC; run tools/build-linux-ffmpeg.py\n");
        return 1;
    }
    if (avcodec_find_encoder_by_name("libx264")) {
        fprintf(stderr, "GPL libx264 must not be enabled in the VSM codec dependency\n");
        return 1;
    }
    const enum AVCodecID decoders[] = { AV_CODEC_ID_H264, AV_CODEC_ID_AAC,
        AV_CODEC_ID_PCM_S16LE, AV_CODEC_ID_PCM_S24LE, AV_CODEC_ID_PCM_S32LE,
        AV_CODEC_ID_PCM_F32LE, AV_CODEC_ID_PCM_F64LE };
    for (unsigned i = 0; i < sizeof(decoders) / sizeof(decoders[0]); ++i) {
        if (!avcodec_find_decoder(decoders[i])) {
            fprintf(stderr, "LGPL FFmpeg needs the VSM playback decoders; run tools/build-linux-ffmpeg.py\n");
            return 1;
        }
    }
    printf("FFmpeg dependency: %s\n", avcodec_license());
    return 0;
}
