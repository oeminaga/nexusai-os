"""`fs_read_whole` of the MicroPython port: a log that grows between its size
and its bytes is measured again, three times at most (2026-12-24)."""
import pathlib
import re
import shutil
import subprocess
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]

STUBS = r"""
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
typedef struct { size_t alloc, len; char *buf; } vstr_t;
static int live;
static void vstr_init_len(vstr_t *v, size_t n) {
    v->alloc = n + 1; v->len = n; v->buf = malloc(n + 1); live++;
}
static void vstr_clear(vstr_t *v) { free(v->buf); v->buf = NULL; live--; }
/* The file grows by `step` before each of the next `grows` reads. */
static unsigned int file_size, step;
static int grows, reads, fail;
static int nexusai_fs_stat(const unsigned char *p, unsigned int n, bool *d, unsigned int *s) {
    (void)p; (void)n; *d = false; *s = file_size; return 0;
}
static int nexusai_fs_read_file(const unsigned char *p, unsigned int n, unsigned char *b,
                                unsigned int cap, unsigned int *got) {
    (void)p; (void)n; reads++;
    if (fail) return fail;
    if (grows > 0) { grows--; file_size += step; }
    if (file_size > cap) return -2;
    memset(b, 'x', file_size); *got = file_size; return 0;
}
"""

MAIN = r"""
static int run(unsigned int size, unsigned int by, int times, int f, size_t cap, size_t want) {
    vstr_t v;
    file_size = size; step = by; grows = times; fail = f; reads = 0;
    int rc = fs_read_whole("/f", 2, size, cap, &v);
    if (rc == 0) { assert(v.len == want && v.buf[0] == 'x'); vstr_clear(&v); }
    assert(live == 0);
    return rc;
}
int main(void) {
    assert(run(100, 0, 0, 0, SIZE_MAX, 100) == 0 && reads == 1);
    assert(run(100, 80, 1, 0, SIZE_MAX, 180) == 0 && reads == 2);
    assert(run(100, 80, 3, 0, SIZE_MAX, 340) == 0 && reads == 4);
    assert(run(100, 80, 99, 0, SIZE_MAX, 0) == -2 && reads == 4);
    /* The limit of the caller holds, also for what grew. */
    assert(run(100, 0, 0, 0, 99, 0) == -2 && reads == 0);
    assert(run(100, 0, 0, 0, 100, 100) == 0);
    assert(run(100, 80, 1, 0, 150, 0) == -2 && reads == 1);
    assert(run(100, 1, 1, 0, 100, 0) == -2 && reads == 1);
    /* Any other failure is not tried again. */
    assert(run(100, 0, 0, -1, SIZE_MAX, 0) == -1 && reads == 1);
    return 0;
}
"""


class FsReadWhole(unittest.TestCase):
    def setUp(self) -> None:
        self.port = (REPO / "micropython_port" / "nexusai_mp.c").read_text(encoding="utf-8")

    def test_retry_rule(self) -> None:
        cc = shutil.which("cc")
        if cc is None:
            self.skipTest("no C compiler")
        rule = re.search(r"^static int fs_read_whole\(.*?^}\n", self.port, re.M | re.S)
        self.assertIsNotNone(rule)
        with tempfile.TemporaryDirectory() as d:
            src = pathlib.Path(d) / "t.c"
            src.write_text(STUBS + rule[0] + MAIN, encoding="utf-8")
            exe = pathlib.Path(d) / "t"
            subprocess.run([cc, "-Wall", "-Werror", "-o", str(exe), str(src)], check=True)
            subprocess.run([str(exe)], check=True)

    def test_both_readers_use_it(self) -> None:
        for name in ("os_read_text", "os_open"):
            body = self.port.split(f"static mp_obj_t {name}(")[1].split("\n}\n")[0]
            self.assertIn("fs_read_whole(", body, name)
            self.assertNotIn("nexusai_fs_read_file(", body, name)


if __name__ == "__main__":
    unittest.main()
