CXX = mpicxx
CXXFLAGS = -std=c++23 -O2 -DNDEBUG -Wall -Wextra -pedantic -Werror -MD -MP
packages = fftw3 hdf5 libxxhash
CPPFLAGS := -Isrc/libs $(shell pkg-config --cflags $(packages))
LDLIBS := $(shell pkg-config --libs $(packages))

spectral: src/bin/spectral.o libspectral.a libcheckpoint.a
	$(CXX) $^ $(LDLIBS) -o $@

libspectral.a: src/libs/spectral/diffusion.o
	$(AR) rcs $@ $^

libcheckpoint.a: src/libs/checkpoint/checkpoint.o
	$(AR) rcs $@ $^

-include src/bin/spectral.d src/libs/spectral/diffusion.d src/libs/checkpoint/checkpoint.d
