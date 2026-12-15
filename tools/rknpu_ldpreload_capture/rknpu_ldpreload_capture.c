// SPDX-License-Identifier: GPL-2.0
/*
 * rknpu_ldpreload_capture — userspace (no kernel module) RKNPU2 regcmd
 * capture via ioctl/mmap interposition.
 *
 * Why this exists
 * ---------------
 * tools/rknpu_capture_regcmd_mod/ (kprobe) and rknpu_capture_regcmd.sh
 * (bpftrace + /dev/mem) both capture the regcmd from *kernel* side. They
 * need root + CONFIG_KPROBES and, for the /dev/mem path, CONFIG_STRICT_DEVMEM=n.
 * On a stock vendor Ubuntu image those are often unavailable.
 *
 * This shim runs entirely in the vendor process (librknnrt) via LD_PRELOAD.
 * It needs no kernel build and no root. It also captures the *weight buffer*
 * the regcmd points at, so you get the packed int4 layout, not just the
 * register writes — see docs/npu/int4-decode-reverse-engineering.md §5c.
 *
 * How it works
 * ------------
 * The regcmd buffer is DMA memory: struct rknpu_task.regcmd_addr is a device
 * address (IOVA/dma_addr), NOT a userspace pointer, so we cannot deref it
 * directly. We reconstruct the device-addr -> userspace-VA mapping by watching
 * the ioctls librknnrt itself makes:
 *
 *   1. DRM_IOCTL_RKNPU_MEM_CREATE  -> (handle, dma_addr, size)     [remember]
 *   2. DRM_IOCTL_RKNPU_MEM_MAP     -> (handle -> mmap offset)      [remember]
 *   3. mmap(fd, ..., offset)       -> (offset -> userspace VA)     [remember]
 *   4. DRM_IOCTL_RKNPU_SUBMIT      -> for each task, resolve
 *                                     regcmd_addr -> dma_addr -> handle -> VA
 *                                     and dump regcmd bytes.        [capture]
 *
 * If a task's regcmd_addr happens to already be a readable userspace VA
 * (some driver builds), we read it directly as a fallback.
 *
 * Build
 * -----
 *   make            # produces rknpu_ldpreload_capture.so (native aarch64 on-board)
 *
 * Use (on the RK3588 board, in the vendor process)
 * ------------------------------------------------
 *   export RKNPU_CAPTURE_DIR=/tmp/rkcap          # output dir (default /tmp/rkcap)
 *   export RKNPU_CAPTURE_MARKER=/tmp/rknpu_capture_marker   # optional, same
 *                                                # convention as the kprobe path
 *   mkdir -p "$RKNPU_CAPTURE_DIR"
 *   LD_PRELOAD=$PWD/rknpu_ldpreload_capture.so <your rknn inference cmd>
 *
 * Output
 * ------
 *   $RKNPU_CAPTURE_DIR/cap<NNN>.regcmd     raw regcmd bytes  (feed to
 *                                          tools/rknpu_diff_offsets.py)
 *   $RKNPU_CAPTURE_DIR/cap<NNN>.weights    referenced weight buffer(s), if
 *                                          resolvable (for layout inspection)
 *   $RKNPU_CAPTURE_DIR/cap<NNN>.meta       text: geometry marker, task fields,
 *                                          resolved addresses
 *
 * Correlation caveats (READ THIS)
 * -------------------------------
 *  - We assume task.regcmd_addr equals the dma_addr returned by MEM_CREATE.
 *    With an IOMMU present that dma_addr is the IOVA the NPU sees, which is
 *    what the task carries. If your kernel reports a different space, the
 *    resolve step logs "UNRESOLVED" to the .meta file — cross-check one
 *    capture against the kprobe path once to validate the assumption on your
 *    board, then trust it.
 *  - Struct offsets mirror third_party/rknpu-driver/rknpu/include/rknpu_ioctl.h.
 *    If that header changes, update the mirrors below.
 *  - regcmd length: we dump regcfg_amount * REGCMD_ENTRY_BYTES. The kprobe
 *    module uses *4; the open int8 generator emits 8-byte NPUOP entries. We
 *    default to a generous dump (both, see REGCMD_ENTRY_BYTES) and record the
 *    raw amount in .meta so you can trim precisely.
 */

#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#include <fcntl.h>

/* ── DRM ioctl identity (independent of struct size) ─────────────────────
 * DRM_IOCTL_RKNPU_* = DRM_IOWR(DRM_COMMAND_BASE + RKNPU_*, ...). We match on
 * the ioctl *type* ('d') and *nr* rather than the full request word, so we
 * don't depend on sizeof(struct) matching the vendor's header exactly.
 */
#define DRM_IOCTL_BASE       'd'
#define DRM_COMMAND_BASE     0x40

/* from rknpu_ioctl.h */
#define RKNPU_ACTION         0x00
#define RKNPU_SUBMIT         0x01
#define RKNPU_MEM_CREATE     0x02
#define RKNPU_MEM_MAP        0x03
#define RKNPU_MEM_DESTROY    0x04
#define RKNPU_MEM_SYNC       0x05

#define NR_SUBMIT      (DRM_COMMAND_BASE + RKNPU_SUBMIT)
#define NR_MEM_CREATE  (DRM_COMMAND_BASE + RKNPU_MEM_CREATE)
#define NR_MEM_MAP     (DRM_COMMAND_BASE + RKNPU_MEM_MAP)

/* Dump this many bytes per regcmd entry. NPUOP entries are 8 bytes; the kprobe
 * module counts *4. Dump 8 to be safe; trailing zeros are harmless and the
 * diff tool ignores equal tails. */
#define REGCMD_ENTRY_BYTES 8

/* ── Struct mirrors — keep in sync with rknpu_ioctl.h ─────────────────────
 * Only the fields we read are laid out precisely; trailing fields are padded
 * generously so we never under-read.
 */
struct rknpu_mem_create {
	uint32_t handle;      /* +0x00 (out) */
	uint32_t flags;       /* +0x04 */
	uint64_t size;        /* +0x08 */
	uint64_t obj_addr;    /* +0x10 */
	uint64_t dma_addr;    /* +0x18 (out) */
	uint64_t sram_size;   /* +0x20 */
	uint32_t core_mask;   /* +0x28 */
	uint32_t _pad[8];
};

struct rknpu_mem_map {
	uint32_t handle;      /* +0x00 */
	uint32_t reserved;    /* +0x04 */
	uint64_t offset;      /* +0x08 (out) mmap pgoff token */
	uint32_t _pad[8];
};

struct rknpu_task {
	uint32_t flags;         /* +0x00 */
	uint32_t op_idx;        /* +0x04 */
	uint32_t enable_mask;   /* +0x08 */
	uint32_t int_mask;      /* +0x0c */
	uint32_t int_clear;     /* +0x10 */
	uint32_t int_status;    /* +0x14 */
	uint32_t regcfg_amount; /* +0x18 */
	uint32_t regcfg_offset; /* +0x1c */
	uint64_t regcmd_addr;   /* +0x20 */
};

struct rknpu_submit {
	uint32_t flags;           /* +0x00 */
	uint32_t timeout;         /* +0x04 */
	uint32_t task_start;      /* +0x08 */
	uint32_t task_number;     /* +0x0c */
	uint32_t task_counter;    /* +0x10 */
	uint32_t _pad0;           /* +0x14 (alignment before u64) */
	uint64_t task_obj_addr;   /* +0x18 -> userspace VA of task array */
	uint32_t iommu_domain_id; /* +0x20 */
	uint32_t reserved;        /* +0x24 */
	uint64_t task_base_addr;  /* +0x28 */
	uint32_t core_mask;       /* +0x2c ... */
};

/* ── device-addr -> VA correlation tables (fixed-size, single-threaded RE) ── */
#define MAXENT 4096
struct mem_ent {
	uint32_t handle;
	uint64_t dma_addr;
	uint64_t size;
	uint64_t map_offset;  /* from MEM_MAP */
	void    *va;          /* from mmap of that offset */
};
static struct mem_ent g_mem[MAXENT];
static int g_mem_n;

/* pending MEM_MAP offset -> handle, resolved when the following mmap lands.
 * librknnrt does MEM_MAP then mmap(offset) back-to-back. */
static uint64_t g_last_map_offset;
static uint32_t g_last_map_handle;

static int   g_cap_seq;
static char  g_dir[1024];

static int   (*real_ioctl)(int, unsigned long, ...);
static void *(*real_mmap)(void *, size_t, int, int, int, off_t);
static void *(*real_mmap64)(void *, size_t, int, int, int, off_t);

static void ensure_init(void)
{
	if (real_ioctl) return;
	real_ioctl  = dlsym(RTLD_NEXT, "ioctl");
	real_mmap   = dlsym(RTLD_NEXT, "mmap");
	real_mmap64 = dlsym(RTLD_NEXT, "mmap64");
	const char *d = getenv("RKNPU_CAPTURE_DIR");
	snprintf(g_dir, sizeof(g_dir), "%s", d ? d : "/tmp/rkcap");
	mkdir(g_dir, 0755); /* best-effort; ignore EEXIST */
}

static struct mem_ent *find_by_handle(uint32_t h)
{
	for (int i = 0; i < g_mem_n; i++)
		if (g_mem[i].handle == h) return &g_mem[i];
	return NULL;
}

/* Resolve a device address to a userspace VA + remaining length within its
 * buffer. Returns NULL if unmapped. */
static void *resolve(uint64_t devaddr, uint64_t *avail)
{
	for (int i = 0; i < g_mem_n; i++) {
		struct mem_ent *m = &g_mem[i];
		if (!m->va || !m->dma_addr) continue;
		if (devaddr >= m->dma_addr && devaddr < m->dma_addr + m->size) {
			uint64_t off = devaddr - m->dma_addr;
			if (avail) *avail = m->size - off;
			return (char *)m->va + off;
		}
	}
	return NULL;
}

static void read_marker(char *out, size_t n)
{
	out[0] = 0;
	const char *mk = getenv("RKNPU_CAPTURE_MARKER");
	if (!mk) return;
	int fd = open(mk, O_RDONLY);
	if (fd < 0) return;
	ssize_t r = read(fd, out, n - 1);
	close(fd);
	if (r > 0) { out[r] = 0; char *nl = strchr(out, '\n'); if (nl) *nl = 0; }
}

static void dump_file(const char *path, const void *buf, size_t len)
{
	int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
	if (fd < 0) return;
	const char *p = buf; size_t left = len;
	while (left) { ssize_t w = write(fd, p, left); if (w <= 0) break; p += w; left -= w; }
	close(fd);
}

static void handle_submit(struct rknpu_submit *s)
{
	if (!s) return;
	struct rknpu_task *tasks = (struct rknpu_task *)(uintptr_t)s->task_obj_addr;
	if (!tasks) return;

	char marker[256];
	read_marker(marker, sizeof(marker));

	uint32_t n = s->task_number ? s->task_number : 1;
	for (uint32_t t = 0; t < n; t++) {
		struct rknpu_task *task = &tasks[t];
		int seq = g_cap_seq++;

		char base[1200], path[1400];
		snprintf(base, sizeof(base), "%s/cap%03d", g_dir, seq);

		/* regcmd bytes */
		uint64_t want = (uint64_t)task->regcfg_amount * REGCMD_ENTRY_BYTES;
		uint64_t avail = 0;
		void *va = resolve(task->regcmd_addr, &avail);
		if (!va) {
			/* fallback: maybe regcmd_addr is already a userspace VA */
			void *cand = (void *)(uintptr_t)task->regcmd_addr;
			if (cand) { va = cand; avail = want; }
		}
		int resolved = va != NULL;
		if (va) {
			uint64_t len = want;
			if (avail && len > avail) len = avail;
			snprintf(path, sizeof(path), "%s.regcmd", base);
			dump_file(path, va, (size_t)len);
		}

		/* meta */
		snprintf(path, sizeof(path), "%s.meta", base);
		char meta[1024];
		int mn = snprintf(meta, sizeof(meta),
			"marker=%s\n"
			"task_index=%u task_number=%u\n"
			"flags=0x%x op_idx=%u enable_mask=0x%x\n"
			"regcfg_amount=%u regcfg_offset=%u\n"
			"regcmd_addr=0x%llx resolved=%d avail=%llu\n"
			"entry_bytes=%d dumped_bytes=%llu\n",
			marker[0] ? marker : "(none)",
			t, n,
			task->flags, task->op_idx, task->enable_mask,
			task->regcfg_amount, task->regcfg_offset,
			(unsigned long long)task->regcmd_addr, resolved,
			(unsigned long long)avail,
			REGCMD_ENTRY_BYTES,
			(unsigned long long)(resolved ? want : 0));
		dump_file(path, meta, mn > 0 ? (size_t)mn : 0);

		/* Best-effort: dump every DMA buffer we know about alongside the
		 * first task, so the weight tile (whose packed int4 layout we want)
		 * is captured too. Only done once per submit to avoid duplication. */
		if (t == 0) {
			for (int i = 0; i < g_mem_n; i++) {
				if (!g_mem[i].va || !g_mem[i].size) continue;
				snprintf(path, sizeof(path), "%s.buf%02d_dma0x%llx.bin",
					base, i, (unsigned long long)g_mem[i].dma_addr);
				dump_file(path, g_mem[i].va, (size_t)g_mem[i].size);
			}
		}
	}
}

int ioctl(int fd, unsigned long request, ...)
{
	ensure_init();

	void *arg;
	va_list ap;
	va_start(ap, request);
	arg = va_arg(ap, void *);
	va_end(ap);

	unsigned int type = (request >> 8) & 0xff;
	unsigned int nr   = request & 0xff;

	int ret = real_ioctl(fd, request, arg);

	if (ret == 0 && type == DRM_IOCTL_BASE) {
		if (nr == NR_MEM_CREATE && arg) {
			struct rknpu_mem_create *mc = arg;
			if (g_mem_n < MAXENT) {
				struct mem_ent *e = &g_mem[g_mem_n++];
				e->handle   = mc->handle;
				e->dma_addr = mc->dma_addr;
				e->size     = mc->size;
				e->map_offset = 0;
				e->va       = NULL;
			}
		} else if (nr == NR_MEM_MAP && arg) {
			struct rknpu_mem_map *mm = arg;
			g_last_map_offset = mm->offset;
			g_last_map_handle = mm->handle;
			struct mem_ent *e = find_by_handle(mm->handle);
			if (e) e->map_offset = mm->offset;
		} else if (nr == NR_SUBMIT && arg) {
			handle_submit((struct rknpu_submit *)arg);
		}
	}
	return ret;
}

/* Record a successful mapping against a MEM_MAP'd handle by its pgoff token.
 * librknnrt may call mmap or mmap64; both funnel here. If it maps the regcmd
 * BO via a raw mmap syscall instead (bypassing libc), we cannot see it — that
 * is the known residual failure mode for userspace capture (see README). */
static void note_mapping(void *va, off_t offset)
{
	if (va == MAP_FAILED) return;
	for (int i = 0; i < g_mem_n; i++) {
		if (g_mem[i].map_offset &&
		    (uint64_t)offset == g_mem[i].map_offset && !g_mem[i].va) {
			g_mem[i].va = va;
			return;
		}
	}
	if (g_last_map_offset && (uint64_t)offset == g_last_map_offset) {
		struct mem_ent *e = find_by_handle(g_last_map_handle);
		if (e && !e->va) e->va = va;
		g_last_map_offset = 0;
	}
}

void *mmap(void *addr, size_t length, int prot, int flags, int fd, off_t offset)
{
	ensure_init();
	void *va = real_mmap(addr, length, prot, flags, fd, offset);
	note_mapping(va, offset);
	return va;
}

void *mmap64(void *addr, size_t length, int prot, int flags, int fd, off_t offset)
{
	ensure_init();
	void *va = real_mmap64 ? real_mmap64(addr, length, prot, flags, fd, offset)
	                       : real_mmap(addr, length, prot, flags, fd, offset);
	note_mapping(va, offset);
	return va;
}
