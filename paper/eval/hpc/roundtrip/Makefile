CXX = clang++
CXXFLAGS = -std=c++23 -O2 -DNDEBUG -Wall -Wextra -pedantic -Werror -MD -MP

roundtrip: src/bin/roundtrip.cpp
	$(CXX) $(CXXFLAGS) $< -lz -o $@

-include roundtrip.d
