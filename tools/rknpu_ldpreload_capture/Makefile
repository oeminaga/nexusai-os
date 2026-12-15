# Build the RKNPU2 userspace regcmd capture shim.
#
# Build ON the RK3588 board (native aarch64), or cross-compile:
#   make                                   # native
#   make CC=aarch64-linux-gnu-gcc          # cross
#
# Produces rknpu_ldpreload_capture.so — use via:
#   LD_PRELOAD=$PWD/rknpu_ldpreload_capture.so <rknn inference cmd>

CC      ?= gcc
CFLAGS  ?= -O2 -fPIC -Wall -Wextra -std=gnu11
LDFLAGS ?= -shared -ldl

TARGET  := rknpu_ldpreload_capture.so
SRC     := rknpu_ldpreload_capture.c

$(TARGET): $(SRC)
	$(CC) $(CFLAGS) $(SRC) $(LDFLAGS) -o $@

.PHONY: clean
clean:
	rm -f $(TARGET)
