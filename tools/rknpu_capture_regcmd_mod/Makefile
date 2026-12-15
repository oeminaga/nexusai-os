# SPDX-License-Identifier: GPL-2.0
# Out-of-tree build of rknpu_capture_regcmd.ko (v2, vendor-rk35xx).
#
# The module includes the RKNPU driver's own headers (struct rknpu_job etc.)
# so struct offsets match the running kernel exactly. RKNPU_INC must point at
# the driver include dir; it defaults to the in-repo third_party copy.
#
# The flash-image pipeline cross-builds this against full kernel source with
# the deployed .config + Module.symvers (see docs/npu/int4-type10-capture-runbook.md).
# On-board building is NOT expected (the vendor headers deb is broken for OOT).

obj-m += rknpu_capture_regcmd.o

RKNPU_INC ?= $(src)/../../third_party/rknpu-driver/rknpu/include
ccflags-y += -I$(RKNPU_INC)

KDIR ?= /lib/modules/$(shell uname -r)/build
PWD  := $(shell pwd)

all:
	$(MAKE) -C $(KDIR) M=$(PWD) modules

clean:
	$(MAKE) -C $(KDIR) M=$(PWD) clean
