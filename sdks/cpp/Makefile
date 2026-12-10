UNAME_S := $(shell uname -s)
CC ?= cc
CXX ?= c++
CFLAGS := -std=c11 -O2 -Wall -Wextra -Werror -fPIC -Iinclude
CXXFLAGS := -std=c++17 -O2 -Wall -Wextra -Werror -Iinclude

ifeq ($(UNAME_S),Darwin)
  HOMEBREW_PREFIX ?= /opt/homebrew
  CPPFLAGS += -I$(HOMEBREW_PREFIX)/opt/curl/include
  LDFLAGS += -L$(HOMEBREW_PREFIX)/opt/curl/lib
  SHLIB := libvartadb.dylib
  SHLIB_FLAGS := -dynamiclib -install_name @rpath/$(SHLIB)
else
  SHLIB := libvartadb.so
  SHLIB_FLAGS := -shared
endif

.PHONY: all test clean

all: $(SHLIB)

$(SHLIB): src/vartadb_c.c include/vartadb.h
	$(CC) $(CFLAGS) $(CPPFLAGS) $(SHLIB_FLAGS) -o $@ src/vartadb_c.c $(LDFLAGS) -lcurl

test_c_cpp: tests/test_c_cpp.cpp $(SHLIB) include/vartadb.hpp
	$(CXX) $(CXXFLAGS) -o $@ tests/test_c_cpp.cpp -L. -lvartadb $(LDFLAGS) -Wl,-rpath,. -lcurl

test: test_c_cpp
	python3 tests/run_cpp_test.py

clean:
	rm -f $(SHLIB) test_c_cpp
