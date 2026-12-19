CXX = mpicxx
CXXFLAGS = -std=c++23 -O2 -DNDEBUG -Wall -Wextra -pedantic -Werror -MD -MP

stencil: src/bin/stencil.o
	$(CXX) $^ -o $@

-include src/bin/stencil.d
