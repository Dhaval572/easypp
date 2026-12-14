// Including a header from src/libs/greeting is all it takes:
// easypp notices it and links the greeting library for you.
#include "greeting/greeting.hpp"

#include <iostream>

int main(int argc, char* argv[])
{
    std::cout << greeting::hello(argc > 1 ? argv[1] : "world") << '\n';
}
