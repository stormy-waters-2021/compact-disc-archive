#include <stdio.h>
#include "cdla.h"
#include "utf8_main.h"

static int utf8_main(int argc, char **argv) {
    if (argc != 2) return 2;
    cdla_disc *disc = cdla_open(argv[1]);
    cdla_track first;
    uint8_t sector[CDLA_SECTOR_SIZE];
    if (!disc || !cdla_track_info(disc, 1, &first) ||
        !cdla_read_sector(disc, first.index01, sector)) {
        fprintf(stderr, "%s\n", cdla_last_error());
        cdla_close(disc);
        return 1;
    }
    printf("%zu discs, %zu tracks on disc 1, first byte %u\n",
           cdla_disc_count(disc), cdla_track_count(disc), (unsigned)sector[0]);
    cdla_close(disc);
    return 0;
}
