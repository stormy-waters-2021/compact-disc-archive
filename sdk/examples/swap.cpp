#include "cdla.h"
#include <iostream>
#include <memory>
#include "utf8_main.h"

static int utf8_main(int argc, char **argv) {
    if (argc != 2) return 2;
    std::unique_ptr<cdla_disc, decltype(&cdla_close)> disc(cdla_open(argv[1]), cdla_close);
    const auto count = disc ? cdla_disc_count(disc.get()) : 0;
    if (!count) {
        std::cerr << cdla_last_error() << '\n';
        return 1;
    }
    for (size_t number = 1; number <= count; ++number) {
        uint8_t data[CDLA_SECTOR_SIZE];
        if (!cdla_select_disc(disc.get(), number) ||
            !cdla_read_sector(disc.get(), 0, data)) {
            std::cerr << cdla_last_error() << '\n';
            return 1;
        }
        std::cout << "Disc " << number << ", first byte " << unsigned(data[0]) << '\n';
    }
    return 0;
}
