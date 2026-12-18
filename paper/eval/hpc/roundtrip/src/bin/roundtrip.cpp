#include <zlib.h>
#include <cstdio>
#include <cstring>

int main() {
    unsigned char input[65536], decoded[sizeof(input)], encoded[2 * sizeof(input)];
    for (unsigned i = 0; i < sizeof(input); ++i) {
        input[i] = static_cast<unsigned char>((i / 256) ^ (i % 256));
    }
    uLongf compressed = sizeof(encoded);
    uLongf size = sizeof(decoded);
    if (compress(encoded, &compressed, input, sizeof(input)) != Z_OK ||
        uncompress(decoded, &size, encoded, compressed) != Z_OK ||
        size != sizeof(input) || std::memcmp(input, decoded, size) != 0) {
        return 1;
    }
    std::printf("%s %s %lu\n", ZLIB_VERSION, zlibVersion(), size);
}
