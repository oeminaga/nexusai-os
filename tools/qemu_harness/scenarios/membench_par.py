"""membench_par: `membench par` and `npu pool primary on|off` with LIVE worker cores (2026-11-17).

Decode-speed plan phase 0.  `membench par` times DRAM streams on 1, 2 and 4
worker cores through the llm_workers pool, and `npu pool primary off` stops
the dispatching core from claiming tiles.  Both only do anything on SMP
boots, and every qemu-hvf build is single_core, so this boots plain TCG
with smp=8 (PSCI works -> cores 4..7 become workers).

The MB/s figures under TCG mean nothing; the scenario checks that every
stage runs, that the pool's participation state is restored afterwards, and
that the single-core refusal path is not taken.
"""
import os
import re

from harness import QemuConsole, qemu_virt_argv


def run(kernel, log, cpu_args):
    mem = os.environ.get("TEST_QEMU_MEM_MB", "2048M")
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, smp=8, mem=mem, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=900)
        out = con.run("npu pool", timeout=60)
        print(f"=== npu pool ===\n{out}")
        assert "workers=0" not in out, f"no workers online under TCG smp=8:\n{out}"
        assert "primary=claims-tiles" in out, f"default primary state missing:\n{out}"

        out = con.run("membench par 64", timeout=900, expect=r"publish-to-first-tile after 5 ms idle[^\n]*\n")
        print(f"=== membench par ===\n{out}")
        assert "pool unavailable" not in out, f"pool refused the roll call:\n{out}"
        assert "pool refused the job" not in out, f"pool refused a run:\n{out}"
        assert re.search(r"core\d measured_mhz=\d+ role=worker", out), f"no worker in roll call:\n{out}"
        for label in ("primary alone:", "1 worker:", "2 workers:", "4 workers:", "workers+primary:"):
            m = re.search(re.escape(label) + r"\s+seq_read=(\d+) memcpy=(\d+) memset=(\d+) MB/s", out)
            assert m, f"missing '{label}' row:\n{out}"
            assert all(int(g) > 0 for g in m.groups()), f"zero rate in '{label}':\n{out}"
        assert "publish-to-first-tile back-to-back: mean_ns=" in out, f"no wake latency:\n{out}"

        # The 4-row SDOT kernel must equal the reference bit for bit.
        out = con.run("npu pool kernel selftest", timeout=300)
        print(f"=== kernel selftest ===\n{out}")
        assert re.search(r"kernel selftest PASS outputs=\d+ mismatches=0", out), f"x4 kernel != ref:\n{out}"

        # membench diag: every trap-free discriminator in one run.
        out = con.run("membench diag 64", timeout=1800, expect=r"membench diag: done[^\n]*\n")
        print(f"=== membench diag ===\n{out}")
        assert "refused" not in out, f"pool refused a diag run:\n{out}"
        cores = re.findall(r"core(\d) mhz=\d+ midr=0x[0-9a-f]+ el=[12] sctlr=0x[0-9a-f]+ mmu=1 dcache=1 icache=1", out)
        assert len(cores) >= 5, f"expected primary + 4 workers with caches on, got {cores}:\n{out}"
        assert re.search(r"l1d_kib=[1-9]\d* l2_kib=[1-9]", out), f"cache sizes not decoded:\n{out}"
        for label in ("primary alone", "1 worker", "all workers"):
            m = re.search(re.escape(label) + r"\s+stream MB/s:\s+read=(\d+) read_pf=(\d+) set=(\d+) set_zva=(\d+) set_nt=(\d+) copy=(\d+)", out)
            assert m and all(int(g) > 0 for g in m.groups()), f"bad stream row '{label}':\n{out}"
            m = re.search(re.escape(label) + r"\s+read window MB/s:\s+16k=(\d+) 256k=(\d+) 2m=(\d+) dram=(\d+)", out)
            assert m and all(int(g) > 0 for g in m.groups()), f"bad window row '{label}':\n{out}"
            assert re.search(re.escape(label) + r"\s+random_load_ns:( c\d=\d+)+", out), f"no latency row '{label}':\n{out}"

        # The bench must hand the pool back exactly as it found it.
        out = con.run("npu pool", timeout=60)
        assert "primary=claims-tiles" in out and "state=enabled" in out, f"pool state not restored:\n{out}"

        out = con.run("npu pool primary off", timeout=60)
        assert "primary OFF" in out, out
        out = con.run("npu pool", timeout=60)
        assert "primary=OFF" in out, out
        # A pooled job still completes with the primary sitting out.
        out = con.run("membench par 64", timeout=900, expect=r"publish-to-first-tile after 5 ms idle[^\n]*\n")
        assert re.search(r"4 workers:\s+seq_read=\d+", out), f"pooled run failed with primary off:\n{out}"
        out = con.run("npu pool", timeout=60)
        assert "primary=OFF" in out, f"bench did not restore the operator's primary=OFF:\n{out}"
        out = con.run("npu pool primary on", timeout=60)
        assert "primary ON" in out, out

        # Reserve workers (2026-11-29): cores 2-3 are enrolled but stay out of
        # the pool until `npu pool little on`; joining and leaving must move
        # the worker count by two and leave pooled jobs correct.
        out = con.run("npu pool", timeout=60)
        m = re.search(r"workers=(\d+)", out)
        assert m and "little=off" in out, f"reserve workers not parked by default:\n{out}"
        base = int(m.group(1))
        out = con.run("npu pool little on", timeout=60)
        assert "little ON" in out, out
        out = con.run("npu pool kernel selftest", timeout=300)
        assert re.search(r"kernel selftest PASS outputs=\d+ mismatches=0", out), f"pooled kernel wrong with reserves in:\n{out}"
        out = con.run("npu pool", timeout=60)
        m = re.search(r"workers=(\d+)", out)
        assert m and int(m.group(1)) == base + 2 and "little=ON" in out, f"reserves did not join (base {base}):\n{out}"
        out = con.run("membench par 64", timeout=900, expect=r"publish-to-first-tile after 5 ms idle[^\n]*\n")
        assert re.search(r"4 workers:\s+seq_read=\d+", out), f"pooled run failed with reserves in:\n{out}"
        out = con.run("npu pool little off", timeout=60)
        assert "little OFF" in out, out
        out = con.run("npu pool kernel selftest", timeout=300)
        assert re.search(r"kernel selftest PASS outputs=\d+ mismatches=0", out), f"pooled kernel wrong after reserves left:\n{out}"
        out = con.run("npu pool", timeout=60)
        m = re.search(r"workers=(\d+)", out)
        assert m and int(m.group(1)) == base and "little=off" in out, f"reserves did not leave (base {base}):\n{out}"
