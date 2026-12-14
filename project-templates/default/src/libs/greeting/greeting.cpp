#include "greeting.hpp"

namespace greeting {

std::string hello(const std::string& name)
{
    return "Hello, " + name + "!";
}

}
