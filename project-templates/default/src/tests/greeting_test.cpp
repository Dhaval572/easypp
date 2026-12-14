// Each file in src/tests is a test program: exit code 0 means it passed.
#include "greeting/greeting.hpp"

#include <cstdio>

int main()
{
    if (greeting::hello("world") != "Hello, world!") {
        std::fprintf(stderr, "unexpected greeting\n");
        return 1;
    }
    return 0;
}
