CXX = clang++
CXXFLAGS = -std=c++23 -O2 -DNDEBUG -Wall -Wextra -pedantic -Werror -MD -MP

philox: src/bin/philox.cpp
	$(CXX) $(CXXFLAGS) $< -o $@

-include philox.d
