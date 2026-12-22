#ifndef CDLA_H
#define CDLA_H
#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

#define CDLA_SDK_ABI 1
#define CDLA_SECTOR_SIZE 2352
#define CDLA_SUBCHANNEL_SIZE 96
enum { CDLA_AUDIO = 0, CDLA_MODE1 = 1, CDLA_MODE2 = 2 };
enum { CDLA_STORED = 0, CDLA_PREGAP = 1, CDLA_POSTGAP = 2 };

typedef struct cdla_disc cdla_disc;

/* LBAs are signed, relative to track 1 INDEX 01. All ends are exclusive. */
typedef struct cdla_track {
    int64_t start, index01, end; /* Includes declared gaps. */
    int32_t mode, number;
} cdla_track;

typedef struct cdla_span {
    int64_t start, end;
    int32_t track, index, mode, source; /* index is -1 for declared gaps. */
} cdla_span;

/* Use the default C calling convention. Serialize calls per handle.
   Keep the archive unchanged. Close each successful open exactly once.
   A null handle or zero result signals failure. Status functions return 1
   on success. Last error is borrowed UTF-8 until the next failure on this
   thread or thread exit. Never free it. */
const char *cdla_last_error(void);
cdla_disc *cdla_open(const char *utf8_path);
void cdla_close(cdla_disc *disc); /* NULL is allowed. */

/* Disc and track numbers start at 1. A failed selection keeps the old disc. */
size_t cdla_disc_count(cdla_disc *disc);
size_t cdla_current_disc(cdla_disc *disc);
int32_t cdla_select_disc(cdla_disc *disc, size_t number);
size_t cdla_track_count(cdla_disc *disc);
int32_t cdla_track_info(cdla_disc *disc, size_t number, cdla_track *out);
int32_t cdla_position(cdla_disc *disc, int64_t lba, cdla_span *out);

/* Supply writable buffers of the stated sizes. Raw main channel only. */
int32_t cdla_read_sector(cdla_disc *disc, int64_t lba, uint8_t out[CDLA_SECTOR_SIZE]);
/* Capacity and return value in sectors. Provide capacity * 2352 bytes.
   Stops at the next index, track, gap or 256 sectors. */
size_t cdla_read_audio(cdla_disc *disc, int64_t lba, uint8_t *out, size_t capacity);
/* Stored SUB bytes in original packing. No synthesis or SBI patches. */
int32_t cdla_read_subchannel(cdla_disc *disc, int64_t lba, uint8_t out[CDLA_SUBCHANNEL_SIZE]);
/* Original SBI bytes, 1 to 1048576 bytes per read. */
uint64_t cdla_sbi_size(cdla_disc *disc);
int32_t cdla_read_sbi(cdla_disc *disc, uint64_t offset, uint8_t *out, size_t len);
/* Original CUE byte count, without a terminator. Pass NULL to query size. */
size_t cdla_cue(cdla_disc *disc, uint8_t *out, size_t capacity);

#ifdef __cplusplus
}
#endif
#endif
