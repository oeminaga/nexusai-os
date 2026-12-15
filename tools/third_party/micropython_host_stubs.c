/* Host-side defaults for the NexusAI VM hardening hooks.
 *
 * The port patch (tools/third_party/patches/micropython/) makes py/vm.c and
 * py/pystack.c call these; the kernel build gets the real ones from
 * micropython_port/nexusai_mp.c.  ports/unix (tests/python) has no such
 * file, so its link failed on a clean runner (first public CI run,
 * 2026-12-14).  On a host every pointer the VM holds is valid and there is
 * nothing to report, so the checks answer "valid" and the reports do nothing.
 * Linked into ports/unix only, by scripts/fetch_micropython.sh --with-unix.
 */
int nexusai_code_state_is_valid(const void *p) { (void)p; return 1; }
int nexusai_heap_obj_is_valid(const void *p) { (void)p; return 1; }
void nexusai_code_state_corrupt_report(const void *p) { (void)p; }
void nexusai_code_state_sp_report(const void *a, const void *b, const void *c, const void *d) {
    (void)a; (void)b; (void)c; (void)d;
}
void nexusai_fun_bc_corrupt_report3(const void *a, const void *b, const char *c, const char *d) {
    (void)a; (void)b; (void)c; (void)d;
}
void nexusai_pystack_corrupt_report(unsigned long a, unsigned long b, unsigned long c, unsigned long d) {
    (void)a; (void)b; (void)c; (void)d;
}
