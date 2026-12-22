#include "cdla.h"
#include <stdio.h>
#include <string.h>
#include "../examples/utf8_main.h"

#define CHECK(expr) do { if (!(expr)) { \
    fprintf(stderr, "Failed at line %d: %s (%s)\n", __LINE__, #expr, cdla_last_error()); \
    cdla_close(disc); return 1; \
} } while (0)

static int check_layouts(const char *path) {
    cdla_disc *disc = cdla_open(path);
    cdla_track track;
    cdla_span span;
    uint8_t data[3 * CDLA_SECTOR_SIZE];
    CHECK(disc && cdla_disc_count(disc) == 3 && cdla_current_disc(disc) == 1);
    CHECK(cdla_track_count(disc) == 1 && cdla_track_info(disc, 1, &track));
    CHECK(track.mode == CDLA_MODE2 && track.start == -1 && track.index01 == 0 && track.end == 2);
    CHECK(cdla_position(disc, -1, &span) && span.index == 0 && span.source == CDLA_STORED);
    CHECK(cdla_read_sector(disc, -1, data) && data[0] == 1);
    CHECK(!cdla_read_audio(disc, 0, data, 1) && !cdla_read_subchannel(disc, 0, data));

    CHECK(cdla_select_disc(disc, 2) && cdla_track_count(disc) == 2);
    CHECK(cdla_track_info(disc, 1, &track) && track.mode == CDLA_AUDIO && track.end == 3);
    CHECK(cdla_track_info(disc, 2, &track) && track.number == 2 && track.mode == CDLA_MODE1);
    CHECK(track.start == 3 && track.index01 == 4 && track.end == 5);
    CHECK(cdla_read_audio(disc, 0, data, 3) == 2);
    for (int lba = 2; lba <= 3; ++lba) {
        CHECK(cdla_position(disc, lba, &span) && span.index == -1);
        CHECK(span.source == (lba == 2 ? CDLA_POSTGAP : CDLA_PREGAP));
        memset(data, 99, sizeof data);
        CHECK(!cdla_read_sector(disc, lba, data) && !cdla_read_audio(disc, lba, data, 1));
        for (size_t i = 0; i < CDLA_SECTOR_SIZE; ++i) CHECK(data[i] == 99);
    }
    CHECK(cdla_read_sector(disc, 4, data) && data[0] == 2);

    CHECK(cdla_select_disc(disc, 3) && cdla_track_count(disc) == 1);
    CHECK(!cdla_track_info(disc, 2, &track) && !cdla_select_disc(disc, 4));
    CHECK(cdla_current_disc(disc) == 3);
    for (int lba = -1; lba <= 1; ++lba) {
        memset(data, 99, sizeof data);
        CHECK(cdla_read_subchannel(disc, lba, data));
        for (size_t i = 0; i < CDLA_SUBCHANNEL_SIZE; ++i) CHECK(data[i] == 42 + lba);
        CHECK(data[CDLA_SUBCHANNEL_SIZE] == 99);
    }
    CHECK(!cdla_read_subchannel(disc, 2, data));
    CHECK(cdla_select_disc(disc, 1) && !cdla_read_subchannel(disc, 0, data));
    CHECK(cdla_read_sector(disc, -1, data) && data[0] == 1);
    cdla_close(disc);
    return 0;
}

static int utf8_main(int argc, char **argv) {
    if (argc != 4) return 2;
    cdla_disc *disc = NULL;
    cdla_close(NULL);
    CHECK(!cdla_open(NULL) && *cdla_last_error());
    CHECK(!cdla_track_count(NULL));
    disc = cdla_open(argv[1]);
    CHECK(disc && cdla_disc_count(disc) == 1 && !cdla_select_disc(disc, 2));
    CHECK(cdla_track_count(disc) == 1);
    cdla_track track;
    CHECK(!cdla_track_info(disc, 0, &track) && !cdla_track_info(disc, 1, NULL));
    CHECK(cdla_track_info(disc, 1, &track));
    CHECK(track.mode == CDLA_AUDIO && track.start == 0 && track.index01 == 0 &&
          track.end == 3 && track.number == 1);
    cdla_span span;
    CHECK(cdla_position(disc, 2, &span) && span.start == 0 && span.end == 3 &&
          span.track == 1 && span.index == 1 && span.source == CDLA_STORED);
    CHECK(!cdla_position(disc, 3, &span));
    uint8_t data[4 * CDLA_SECTOR_SIZE];
    CHECK(cdla_cue(disc, NULL, 0) == 57 && !cdla_cue(disc, data, 56));
    CHECK(cdla_cue(disc, data, sizeof data) == 57 && !memcmp(data, "FILE ", 5));
    CHECK(!cdla_read_sector(disc, 0, NULL));
    CHECK(!cdla_read_sector(disc, -1, data) && *cdla_last_error());
    CHECK(!cdla_read_subchannel(disc, 0, data));
    CHECK(!cdla_read_audio(disc, 0, data, 0));
    cdla_close(disc);

    disc = cdla_open(argv[2]);
    CHECK(disc && cdla_disc_count(disc) == 2 && cdla_current_disc(disc) == 1);
    for (size_t i = 0; i < 3; ++i) {
        size_t number = 1 + i % 2;
        CHECK(cdla_select_disc(disc, number));
        CHECK(!cdla_select_disc(disc, 3) && cdla_current_disc(disc) == number);
        CHECK(cdla_sbi_size(disc) == 3 && cdla_read_sbi(disc, 0, data, 3));
        CHECK(data[0] == 255 && data[1] == 0 && data[2] == number);
        CHECK(!cdla_read_sbi(disc, 1, data, 3));
        memset(data, 42, sizeof data);
        CHECK(cdla_read_audio(disc, 0, data, 4) == 3);
        for (size_t j = 0; j < sizeof data; ++j) {
            size_t sector = j / CDLA_SECTOR_SIZE;
            CHECK(data[j] == (sector == 3 ? 42 : sector == 1 ? number : 17));
        }
        CHECK(cdla_read_sector(disc, 1, data));
        for (size_t j = 0; j < CDLA_SECTOR_SIZE; ++j) CHECK(data[j] == number);
    }
    cdla_close(disc);
    return check_layouts(argv[3]);
}
