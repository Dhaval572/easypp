#include <Random123/philox.h>
#include <cstdint>
#include <cstdio>

int main() {
    // Count points strictly inside a quarter circle using integer coordinates.
    constexpr std::uint32_t samples = 1U << 16;
    constexpr std::uint64_t radius = 1U << 16;
    const r123::Philox4x32 generator;
    const r123::Philox4x32::key_type key = {{123, 456}};
    std::uint32_t hits = 0;
    for (std::uint32_t i = 0; i < samples; ++i) {
        const auto point = generator({{i, 0, 0, 0}}, key);
        const std::uint64_t x = point[0] >> 16;
        const std::uint64_t y = point[1] >> 16;
        hits += x * x + y * y < radius * radius;
    }
    std::printf("%u/%u\n", hits, samples);
}
