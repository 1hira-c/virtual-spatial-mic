/* VSM codec dependency policy. SPDX-License-Identifier: MIT */
#pragma once
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libswscale/swscale.h>
#include <libswresample/swresample.h>
#include <stdio.h>
#include <string.h>

static int vsm_codec_policy(char *error, size_t size) {
    const char *licenses[] = {avformat_license(), avcodec_license(), avutil_license(), swscale_license(), swresample_license()};
    for (unsigned i = 0; i < sizeof(licenses) / sizeof(licenses[0]); i++) {
        if (strcmp(licenses[i], "LGPL version 2.1 or later") != 0) {
            snprintf(error, size, "VSM requires LGPL-2.1 FFmpeg without GPL/nonfree components; found %s. Run tools/build-linux-ffmpeg.py", licenses[i]);
            return -1;
        }
    }
    return 0;
}
