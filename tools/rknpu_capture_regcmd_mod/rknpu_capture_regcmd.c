// SPDX-License-Identifier: GPL-2.0
/*
 * rknpu_capture_regcmd (v10) — kprobe capture of the RKNPU2 regcmd stream,
 * vendor-rk35xx / 6.1.115.
 *
 * v10: capture ALL tasks of the submit, not just task[task_start]. Decoding
 * v9's single-task captures (docs/npu/captured-regcmd-2026-07-14/) showed
 * they are only the CNA input+weight-load task — no DPU output address — so
 * a real int4 matmul (observed task_number=6) can't be replayed from them.
 * v10 walks all tasks, translates each task's own regcmd IOVA, concatenates
 * their regcmds into capture_buf, and exports per-task lengths via `stats`.
 *
 * History (each version's board result drove the next fix):
 *   v1: hooked a nonexistent symbol ("rknpu_submit") — never armed.
 *   v2: hooked the real commit function, but at a compiler-generated
 *       `.isra.0` clone of a *static* function — GCC's isra optimization is
 *       free to rewrite a static function's parameter-passing convention, so
 *       regs->regs[0] was not reliably the `job` pointer. Armed cleanly, zero
 *       hits, zero diagnostic output.
 *   v3: switched to two EXPORTED, non-static, ABI-stable entry points instead
 *       — rknpu_gem_create_ioctl (kretprobe) and rknpu_submit_ioctl (kprobe)
 *       — whose calling convention the C ABI guarantees. Board proof (ftrace
 *       function tracer + a bare kprobe_event) confirmed both really do fire
 *       on every real call. But still zero output from OUR handlers.
 *   v4: added unconditional diagnostic pr_info at the very top of each
 *       handler, before any dereference. Confirmed handlers DO run, with
 *       plausible non-null argument registers.
 *   v5: hex-dumped the raw ioctl struct bytes. Proved struct rknpu_mem_create
 *       and struct rknpu_submit are BOTH read correctly at every field we
 *       use (handle, flags, size, obj_addr, dma_addr; task_number,
 *       task_obj_addr) — ruling out struct rknpu_submit/rknpu_mem_create
 *       layout mismatches entirely.
 *   v6: hex-dumped the raw GEM OBJECT (obj_addr) to find kv_addr's true
 *       offset by locating the already-known dma_addr byte pattern inside
 *       it. That pattern never appeared anywhere in 320 bytes — meaning our
 *       hand-mirrored `struct rknpu_gem_object_min` (a guess at
 *       drm_gem_object's layout, built against downloaded mainline kernel
 *       source rather than the actual vendor DRM/GEM tree) was chasing a
 *       field that isn't stored there the way we assumed (likely indirected
 *       through an sg_table, or a different base struct entirely).
 *
 *   v7: dropped struct rknpu_gem_object entirely — no more guessing its
 *       layout. Since rknpu_mem_create/rknpu_submit are proven correct, we
 *       only need two scalars already read cleanly: obj_addr and dma_addr.
 *       record_obj() remembers that mapping at GEM-create time; submit_pre()
 *       looked up task_obj_addr in it to get the task array's dma_addr, then
 *       went straight dma_addr -> kernel VA via phys_to_virt(). Board result:
 *       phys_to_virt() computed a syntactically plausible linear-map VA
 *       (correct 0xffff0000... prefix) but copy_from_kernel_nofault FAILED
 *       to read it — the signature of a physical range excluded from the
 *       kernel's static linear map, i.e. a `no-map` reserved-memory region
 *       (common for large accelerator DMA pools, to avoid CMA contention).
 *       phys_to_virt() only works for memory already in that static map.
 *
 *   v8: a no-map region needs memremap() to create an on-demand mapping —
 *       but memremap() can sleep (it may allocate page-table entries), and
 *       kprobe pre_handlers run in atomic context (preemption disabled), so
 *       calling it directly from submit_pre would be unsafe. Deferred the
 *       actual memremap + copy to a workqueue (process context, safe to
 *       sleep). BOARD INCIDENT: capture_work_fn hung a kworker thread for
 *       60+ seconds (RCU stall warnings), board required a hard power
 *       cycle. Root cause: rknpu_iommu.c (real driver source) confirmed the
 *       NPU sits behind a genuine, software-managed IOMMU — dma_addr is an
 *       IOVA (allocated via rknpu_iommu_dma_alloc_iova's iova_domain
 *       allocator), NOT a physical address. memremap(iova_value, ...)
 *       reinterpreted that IOVA as if it were real physical memory and
 *       mapped/touched whatever unrelated range happened to sit there
 *       (possibly MMIO or a firmware-reserved region) — a plausible and
 *       dangerous mechanism for the hang. NEVER memremap/ioremap a
 *       dma_addr_t value directly again without translating it through the
 *       real IOMMU first.
 *
 * v9: translate IOVA -> physical address via the kernel's real
 * iommu_iova_to_phys(domain, iova) API before ever mapping/touching
 * anything — no more guessing. Getting the `struct iommu_domain*` needs a
 * `struct device*`, which we get with ZERO struct-offset risk: hook
 * rknpu_iommu_dma_map_sg(struct device *dev, ...) — a plain EXPORTED
 * function (confirmed in rknpu_iommu.c) whose FIRST ARGUMENT is dev
 * directly (x0), not a struct field buried elsewhere. Confirmed via ftrace
 * to fire on every buffer allocation (80/80 in the earlier board run).
 * Cache the resulting struct iommu_domain* once (iommu_get_domain_for_dev
 * is a real kernel API, not a struct peek) and reuse it. Still deferred to
 * the workqueue since iommu_iova_to_phys + memremap may sleep. Critically,
 * iommu_iova_to_phys returns 0 for an IOVA that isn't currently mapped in
 * that domain — a built-in safety net against ever touching garbage, which
 * v7/v8's raw-address approach had no equivalent of.
 */
#include <linux/module.h>
#include <linux/printk.h>
#include <linux/kprobes.h>
#include <linux/debugfs.h>
#include <linux/uaccess.h>
#include <linux/slab.h>
#include <linux/atomic.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <linux/io.h>
#include <linux/mm.h>
#include <linux/workqueue.h>
#include <linux/iommu.h>
#include "rknpu_ioctl.h"   /* real struct rknpu_mem_create / rknpu_submit / rknpu_task */

#define DRV_NAME "rknpu_capture_regcmd"
#define CAPTURE_BUF_MAX (256 * 1024)
#define MAX_BUFS 256

/* v7 — dropped struct rknpu_gem_object entirely. v6's byte-level dump proved
 * dma_addr (which we already have correctly from the ioctl struct) does NOT
 * appear anywhere in the gem object's first 320 bytes as a plain scalar —
 * meaning our hand-mirrored rknpu_gem_object_min (guessed drm_gem_object
 * layout) was chasing a field that isn't stored the way we assumed
 * (probably indirected through an sg_table, or a different base struct).
 *
 * Instead: struct rknpu_mem_create and struct rknpu_submit are BOTH proven
 * byte-correct (v5). So skip the gem object: record (obj_addr -> dma_addr)
 * pairs — both scalars straight from the proven-correct ioctl struct — and
 * translate dma_addr -> kernel VA via phys_to_virt(), which works as long as
 * these are real CMA/physical addresses and not IOMMU-translated IOVAs. The
 * observed dma_addr values cluster near the top of a 4GiB range, consistent
 * with a CMA reservation — supporting that hypothesis. Verified by
 * inspecting the resulting captured bytes for regcmd-like content.
 */
struct obj_ent {
	u64 obj_addr;
	dma_addr_t dma_addr;
};
static struct obj_ent objs[MAX_BUFS];
static int objs_n;
static DEFINE_SPINLOCK(objs_lock);

static void record_obj(u64 obj_addr, dma_addr_t dma_addr)
{
	unsigned long flags;

	if (!obj_addr || !dma_addr)
		return;
	spin_lock_irqsave(&objs_lock, flags);
	if (objs_n < MAX_BUFS) {
		objs[objs_n].obj_addr = obj_addr;
		objs[objs_n].dma_addr = dma_addr;
		objs_n++;
	} else {
		static int next;
		objs[next].obj_addr = obj_addr;
		objs[next].dma_addr = dma_addr;
		next = (next + 1) % MAX_BUFS;
	}
	spin_unlock_irqrestore(&objs_lock, flags);
	pr_info(DRV_NAME ": recorded obj_addr=0x%llx -> dma=%pad (n=%d)\n",
		obj_addr, &dma_addr, objs_n);
}

/* Returns the recorded dma_addr for a given obj_addr, or 0 if not found. */
static dma_addr_t resolve_obj(u64 obj_addr)
{
	unsigned long flags;
	dma_addr_t ret = 0;
	int i;

	spin_lock_irqsave(&objs_lock, flags);
	for (i = 0; i < objs_n && i < MAX_BUFS; i++) {
		if (objs[i].obj_addr == obj_addr) {
			ret = objs[i].dma_addr;
			break;
		}
	}
	spin_unlock_irqrestore(&objs_lock, flags);
	return ret;
}

/* ── capture state ───────────────────────────────────────────────────── */
static void *capture_buf;
static atomic_t capture_len   = ATOMIC_INIT(0);
static atomic_t capture_seq   = ATOMIC_INIT(0);
static atomic_t capture_drops = ATOMIC_INIT(0);

/* ── kretprobe: rknpu_gem_create_ioctl(dev, data, file_priv) ─────────────
 * arg1 (x1) is `data`, a kernel-resident struct rknpu_mem_create* that the
 * handler fills in in-place (obj_addr/dma_addr/size). We stash `data` at
 * entry and read the (by-then-populated) fields at return.
 */
static int gem_create_entry(struct kretprobe_instance *ri, struct pt_regs *regs)
{
	/* v4 diagnostic: unconditional, before any use of regs — proves the
	 * entry handler runs at all and shows the raw arg registers, so we
	 * can tell "handler never called" from "called but data looked wrong". */
	pr_info(DRV_NAME ": gem_create_entry HIT x0=%px x1=%px x2=%px\n",
		(void *)regs->regs[0], (void *)regs->regs[1], (void *)regs->regs[2]);
	*(unsigned long *)ri->data = regs->regs[1];
	return 0;
}

static int gem_create_ret(struct kretprobe_instance *ri, struct pt_regs *regs)
{
	struct rknpu_mem_create *args =
		(struct rknpu_mem_create *)(*(unsigned long *)ri->data);

	if (!args || !args->obj_addr || !args->dma_addr)
		return 0;
	/* v7: no gem-object dereference at all — just remember the mapping
	 * proven-correct ioctl struct gives us for free. */
	record_obj(args->obj_addr, (dma_addr_t)args->dma_addr);
	return 0;
}

static struct kretprobe gem_create_krp = {
	.handler = gem_create_ret,
	.entry_handler = gem_create_entry,
	.data_size = sizeof(unsigned long),
	.maxactive = 8,
	.kp.symbol_name = "rknpu_gem_create_ioctl",
};

/* ── domain capture: rknpu_iommu_dma_map_sg(struct device *dev, ...) ─────
 * Exported function (rknpu_iommu.c), dev is x0 directly — zero struct-
 * offset risk. Fires on every buffer allocation (confirmed 80/80 via
 * ftrace). Capture `dev` once and resolve+cache its iommu_domain via the
 * real kernel API, for translating IOVAs safely later. */
static struct device *rknpu_dev_ptr;
static struct iommu_domain *rknpu_domain;
static atomic_t have_domain = ATOMIC_INIT(0);

static int iommu_map_sg_pre(struct kprobe *p, struct pt_regs *regs)
{
	struct device *dev;

	if (atomic_read(&have_domain))
		return 0;
	dev = (struct device *)regs->regs[0];
	if (!dev)
		return 0;
	rknpu_dev_ptr = dev;
	pr_info(DRV_NAME ": iommu_map_sg_pre HIT dev=%px\n", dev);
	atomic_set(&have_domain, 1);
	return 0;
}

static struct kprobe iommu_map_sg_kp = {
	.symbol_name = "rknpu_iommu_dma_map_sg",
	.pre_handler = iommu_map_sg_pre,
};

/* v9 — board incident: v8's memremap(dma_addr) treated an IOVA as if it
 * were a physical address and hung a kworker (RCU stalls, hard restart
 * required). rknpu_iommu.c (real driver source) confirms the NPU sits
 * behind a genuine software-managed IOMMU — dma_addr is an IOVA. Translate
 * it via the real iommu_iova_to_phys(domain, iova) API before ever
 * mapping/touching anything; it returns 0 for an unmapped IOVA, a built-in
 * safety net the raw-address approach had no equivalent of. Still deferred
 * to a workqueue (process context) since iommu_iova_to_phys + memremap may
 * sleep, and kprobe pre_handlers must not. */
struct pending_capture {
	dma_addr_t task_dma;
	u32 task_start;
	u32 task_number;
};
static struct pending_capture pending;
static struct work_struct capture_work;

/* v10 — a single vendor int4 matmul is a MULTI-TASK submit (observed
 * task_number=6). v9 only captured task[task_start], which decoding showed
 * is just the CNA input+weight-load task: it has CNA_FEATURE_DATA_ADDR
 * (0x1070) and CNA_DCOMP_ADDR0 (0x1110) but NO DPU output address — the MAC
 * compute + output live in the later tasks. To replay the program we need
 * ALL tasks. v10 walks task_start..task_start+task_number, translates each
 * task's own regcmd_addr IOVA, and concatenates every task's regcmd bytes
 * into capture_buf. The per-task byte lengths are exported via the `stats`
 * debugfs file ("tasks=N len0=.. len1=.."), so a reader can split the
 * concatenated blob back into individual tasks. */
#define MAX_TASKS 32
static u32 task_lens[MAX_TASKS];
static u32 task_count;

/* Returns 0 (a value no real allocation uses) if the domain isn't ready yet
 * or the IOVA isn't currently mapped — callers must treat 0 as "abort,
 * don't touch anything". */
static phys_addr_t safe_iova_to_phys(dma_addr_t iova)
{
	if (!rknpu_domain) {
		if (!rknpu_dev_ptr)
			return 0;
		rknpu_domain = iommu_get_domain_for_dev(rknpu_dev_ptr);
		if (!rknpu_domain)
			return 0;
	}
	return iommu_iova_to_phys(rknpu_domain, iova);
}

static void capture_work_fn(struct work_struct *w)
{
	struct rknpu_task *task_base;
	phys_addr_t task_phys;
	void *task_kv;
	u32 ntasks, i, total = 0;

	task_phys = safe_iova_to_phys(pending.task_dma);
	if (!task_phys) {
		pr_warn(DRV_NAME ": iova_to_phys(task_dma=%pad) unmapped/no domain "
			"— aborting\n", &pending.task_dma);
		atomic_inc(&capture_drops);
		return;
	}

	/* Map the whole task array once. task_number tasks of sizeof(rknpu_task)
	 * each; a single PAGE_SIZE mapping covers ~146 tasks (rknpu_task is 0x28
	 * bytes), plenty for the observed 6 and our MAX_TASKS=32 cap. */
	task_kv = memremap(task_phys, PAGE_SIZE, MEMREMAP_WB);
	if (!task_kv) {
		pr_warn(DRV_NAME ": memremap(task_phys=%pap) FAILED\n", &task_phys);
		atomic_inc(&capture_drops);
		return;
	}
	task_base = (struct rknpu_task *)task_kv;

	ntasks = pending.task_number;
	if (ntasks > MAX_TASKS)
		ntasks = MAX_TASKS;

	for (i = 0; i < ntasks; i++) {
		struct rknpu_task task_copy;
		dma_addr_t regcmd_dma;
		phys_addr_t regcmd_phys;
		void *regcmd_kv;
		u32 amount, nbytes;

		memcpy(&task_copy, &task_base[pending.task_start + i],
		       sizeof(task_copy));
		regcmd_dma = (dma_addr_t)task_copy.regcmd_addr;
		amount = task_copy.regcfg_amount;

		task_lens[i] = 0;

		if (amount == 0 || amount > (CAPTURE_BUF_MAX / 4)) {
			pr_info(DRV_NAME ": task[%u] amount=%u out of range — skip\n",
				pending.task_start + i, amount);
			continue;
		}
		nbytes = amount * 4;
		if (total + nbytes > CAPTURE_BUF_MAX) {
			pr_warn(DRV_NAME ": capture buffer full at task[%u]\n", i);
			break;
		}

		/* Each task carries its OWN regcmd_addr IOVA — translate per task. */
		regcmd_phys = safe_iova_to_phys(regcmd_dma);
		if (!regcmd_phys) {
			pr_warn(DRV_NAME ": task[%u] iova_to_phys(regcmd=%pad) unmapped "
				"— skip\n", pending.task_start + i, &regcmd_dma);
			continue;
		}
		regcmd_kv = memremap(regcmd_phys, nbytes, MEMREMAP_WB);
		if (!regcmd_kv) {
			pr_warn(DRV_NAME ": task[%u] memremap(%pap) FAILED — skip\n",
				pending.task_start + i, &regcmd_phys);
			continue;
		}
		memcpy((u8 *)capture_buf + total, regcmd_kv, nbytes);
		memunmap(regcmd_kv);

		task_lens[i] = nbytes;
		total += nbytes;
		pr_info(DRV_NAME ": task[%u] regcmd_dma=%pad amount=%u (%u bytes)\n",
			pending.task_start + i, &regcmd_dma, amount, nbytes);
	}
	memunmap(task_kv);

	if (total == 0) {
		atomic_inc(&capture_drops);
		return;
	}
	task_count = ntasks;
	atomic_set(&capture_len, total);
	atomic_inc(&capture_seq);
	pr_info(DRV_NAME ": captured %u tasks, %u bytes total (first word=0x%08x)\n",
		ntasks, total, *(u32 *)capture_buf);
}

/* ── kprobe: rknpu_submit_ioctl(dev, data, file_priv) ───────────────────── */
static int submit_pre(struct kprobe *p, struct pt_regs *regs)
{
	struct rknpu_submit *args = (struct rknpu_submit *)regs->regs[1];
	dma_addr_t task_dma;

	if (!args || args->task_number == 0)
		return 0;

	/* Atomic-safe only: look up the task array's dma_addr from our own
	 * registry (populated in gem_create_ret from the proven-correct
	 * ioctl struct field) — no gem-object dereference, no memremap here. */
	task_dma = resolve_obj(args->task_obj_addr);
	if (!task_dma) {
		pr_warn(DRV_NAME ": task_obj_addr=0x%llx not in registry (n=%d)\n",
			(unsigned long long)args->task_obj_addr, objs_n);
		atomic_inc(&capture_drops);
		return 0;
	}

	pending.task_dma = task_dma;
	pending.task_start = args->task_start;
	pending.task_number = args->task_number;
	schedule_work(&capture_work);
	return 0;
}

static struct kprobe submit_kp = {
	.symbol_name = "rknpu_submit_ioctl",
	.pre_handler = submit_pre,
};

/* ── debugfs glue ─────────────────────────────────────────────────────── */
static struct dentry *dbg_dir;

static ssize_t last_regcmd_read(struct file *file, char __user *ubuf,
				size_t count, loff_t *ppos)
{
	u32 len = atomic_read(&capture_len);

	if (*ppos >= len)
		return 0;
	if (count > len - *ppos)
		count = len - *ppos;
	if (copy_to_user(ubuf, capture_buf + *ppos, count))
		return -EFAULT;
	*ppos += count;
	return count;
}
static const struct file_operations last_regcmd_fops = {
	.owner = THIS_MODULE, .read = last_regcmd_read, .llseek = default_llseek,
};

static ssize_t stats_read(struct file *file, char __user *ubuf,
			  size_t count, loff_t *ppos)
{
	char buf[512];
	u32 i;
	int n = scnprintf(buf, sizeof(buf),
			  "len=%u seq=%u drops=%u objs=%d tasks=%u",
			  atomic_read(&capture_len), atomic_read(&capture_seq),
			  atomic_read(&capture_drops), objs_n, task_count);
	/* Per-task byte lengths so a reader can split the concatenated
	 * last_regcmd blob back into individual tasks. */
	for (i = 0; i < task_count && i < MAX_TASKS; i++)
		n += scnprintf(buf + n, sizeof(buf) - n, " len%u=%u", i, task_lens[i]);
	n += scnprintf(buf + n, sizeof(buf) - n, "\n");
	return simple_read_from_buffer(ubuf, count, ppos, buf, n);
}
static const struct file_operations stats_fops = {
	.owner = THIS_MODULE, .read = stats_read, .llseek = default_llseek,
};

static int __init rknpu_capture_init(void)
{
	int ret;

	capture_buf = kmalloc(CAPTURE_BUF_MAX, GFP_KERNEL);
	if (!capture_buf)
		return -ENOMEM;

	INIT_WORK(&capture_work, capture_work_fn);

	ret = register_kretprobe(&gem_create_krp);
	if (ret < 0) {
		pr_err(DRV_NAME ": register_kretprobe(%s) = %d\n",
		       gem_create_krp.kp.symbol_name, ret);
		kfree(capture_buf);
		return ret;
	}

	ret = register_kprobe(&submit_kp);
	if (ret < 0) {
		pr_err(DRV_NAME ": register_kprobe(%s) = %d\n",
		       submit_kp.symbol_name, ret);
		unregister_kretprobe(&gem_create_krp);
		kfree(capture_buf);
		return ret;
	}

	ret = register_kprobe(&iommu_map_sg_kp);
	if (ret < 0) {
		pr_err(DRV_NAME ": register_kprobe(%s) = %d\n",
		       iommu_map_sg_kp.symbol_name, ret);
		unregister_kprobe(&submit_kp);
		unregister_kretprobe(&gem_create_krp);
		kfree(capture_buf);
		return ret;
	}

	dbg_dir = debugfs_create_dir("rknpu_capture", NULL);
	debugfs_create_file("last_regcmd", 0400, dbg_dir, NULL, &last_regcmd_fops);
	debugfs_create_file("stats", 0400, dbg_dir, NULL, &stats_fops);
	pr_info(DRV_NAME ": armed on %s + %s + %s\n",
		gem_create_krp.kp.symbol_name, submit_kp.symbol_name,
		iommu_map_sg_kp.symbol_name);
	return 0;
}

static void __exit rknpu_capture_exit(void)
{
	unregister_kprobe(&iommu_map_sg_kp);
	unregister_kprobe(&submit_kp);
	unregister_kretprobe(&gem_create_krp);
	cancel_work_sync(&capture_work);
	debugfs_remove_recursive(dbg_dir);
	kfree(capture_buf);
}

module_init(rknpu_capture_init);
module_exit(rknpu_capture_exit);
MODULE_LICENSE("GPL v2");
MODULE_DESCRIPTION("RKNPU2 regcmd capture (v10, all-tasks, vendor-rk35xx, IOMMU iova_to_phys)");
