#ifndef CDLA_EXAMPLES_UTF8_MAIN_H
#define CDLA_EXAMPLES_UTF8_MAIN_H

/* cdla_open expects UTF-8. Windows narrow argv uses the system code page. */
static int utf8_main(int argc, char **argv);

#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>

int wmain(int argc, wchar_t **wide) {
    char **argv = (char **)calloc((size_t)argc + 1, sizeof(*argv));
    if (!argv) return 1;

    int i;
    for (i = 0; i < argc; ++i) {
        int size = WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, wide[i], -1,
                                       NULL, 0, NULL, NULL);
        if (!size) break;
        argv[i] = (char *)malloc((size_t)size);
        if (!argv[i] || !WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, wide[i], -1,
                                              argv[i], size, NULL, NULL)) break;
    }
    int result = 1;
    if (i == argc) {
        result = utf8_main(argc, argv);
    } else {
        fprintf(stderr, "Could not convert argument %d to UTF-8\n", i);
    }
    for (i = 0; i < argc; ++i) free(argv[i]);
    free(argv);
    return result;
}
#else
int main(int argc, char **argv) {
    return utf8_main(argc, argv);
}
#endif
#endif
