UNAME_S := $(shell uname -s)
CC ?= cc
CFLAGS := -std=c11 -O2 -Wall -Wextra -Werror -fPIC -Iinclude

ifeq ($(UNAME_S),Darwin)
  HOMEBREW_PREFIX ?= /opt/homebrew
  CPPFLAGS += -I$(HOMEBREW_PREFIX)/opt/unixodbc/include -I$(HOMEBREW_PREFIX)/opt/curl/include
  LDFLAGS += -L$(HOMEBREW_PREFIX)/opt/unixodbc/lib -L$(HOMEBREW_PREFIX)/opt/curl/lib
  SHLIB := libvartadb_odbc.dylib
  SHLIB_FLAGS := -dynamiclib -install_name @rpath/$(SHLIB)
else
  SHLIB := libvartadb_odbc.so
  SHLIB_FLAGS := -shared
endif

LIBS := -lodbc -lcurl

.PHONY: all test clean

all: $(SHLIB)

$(SHLIB): src/varta_odbc.c include/varta_odbc.h
	$(CC) $(CFLAGS) $(CPPFLAGS) $(SHLIB_FLAGS) -o $@ src/varta_odbc.c $(LDFLAGS) -lcurl

test_odbc: tests/test_odbc.c $(SHLIB)
	$(CC) $(CFLAGS) $(CPPFLAGS) -o $@ tests/test_odbc.c -L. -lvartadb_odbc $(LDFLAGS) -Wl,-rpath,. $(LIBS)

test: test_odbc
	python3 tests/run_odbc_test.py

clean:
	rm -f $(SHLIB) test_odbc
