// The `re` module of this port.
//
// The object layer started as extmod/modre.c and the matcher as
// lib/re1.5/recursiveloop.c; third_party/micropython itself stays unpatched
// and still supplies lib/re1.5's compiler and class tests.
//   modre.c:          MIT, Copyright (c) 2014 Paul Sokolovsky
//   recursiveloop.c:  BSD-style, Copyright 2007-2009 Russ Cox
//
// Why not the stock module (2026-12-22):
//   * its compiler recurses once per '(' without a stack check and runs past
//     the end of a pattern such as "[a-", so a pattern could crash the kernel;
//   * sub() hands a callback a match object that lives on the Python stack
//     and is gone when sub() returns;
//   * a match is one native call: (a+)+b on a long string would hang the
//     console and every listener until the watchdog resets the board;
//   * it silently means something else than Python does for r"\n" (the letter
//     n), "\b" (the letter b), "x{3}" (literal text), and "." on "é" (half a
//     character).
// So: re_translate() checks every pattern BEFORE re1.5 sees it, refuses what
// the engine cannot do, and spells out {n,m}; the matcher polls the VM hook.
#include <string.h>

#include "py/runtime.h"
#include "py/objstr.h"
#include "py/objtuple.h"
#include "py/stackctrl.h"
#include "py/unicode.h"

#include "lib/re1.5/re1.5.h"

#define RE_MAX_DEPTH   (32)     // nested groups; re1.5's compiler recurses per group
#define RE_MAX_PATTERN (2048)   // bytes, after {n,m} is written out
#define RE_MAX_REPEAT  (255)

extern void nexusai_vm_hook_c(void);

typedef struct _nx_re_obj_t {
    mp_obj_base_t base;
    mp_obj_t pattern;           // as given; decides str or bytes
    ByteProg prog;              // last: flexible array
} nx_re_obj_t;

typedef struct _nx_match_obj_t {
    mp_obj_base_t base;
    mp_obj_t str;               // keeps the text the caps point into alive
    size_t num;                 // groups, the whole match included
    const char *caps[];
} nx_match_obj_t;

STATIC const mp_obj_type_t nx_re_type;
STATIC const mp_obj_type_t nx_match_type;

STATIC NORETURN void re_bad(mp_rom_error_text_t why) {
    mp_raise_ValueError(why);
}

// ─── Pattern check and translation ───────────────────────────────────────────

STATIC bool is_quantifier(const char *p, const char *end) {
    return p < end && (*p == '*' || *p == '+' || *p == '?');
}

STATIC bool is_named_class(char c) {
    return strchr("dDwWsS", c) != NULL && c != 0;
}

// The character after a backslash, when it is not a named class.
STATIC char re_escape_char(char c) {
    switch (c) {
        case 'n': return '\n';
        case 't': return '\t';
        case 'r': return '\r';
        case 'f': return '\f';
        case 'v': return '\v';
        default: break;
    }
    if (c == 0 || unichar_isalpha((byte)c) || unichar_isdigit((byte)c)) {
        re_bad(MP_ERROR_TEXT("regex: unsupported escape"));
    }
    return c;
}

// {n}, {n,}, {,m} or {n,m} at p ('{')?  Anything else is literal text, as in
// Python.  max = -1: no upper limit.
STATIC const char *re_braces(const char *p, const char *end, int *min, int *max) {
    int v[2] = {0, -1};
    bool digits[2] = {false, false};
    int k = 0;
    for (p++; p < end && *p != '}'; p++) {
        if (*p == ',' && k == 0) {
            k = 1;
        } else if (*p >= '0' && *p <= '9') {
            v[k] = (digits[k] ? v[k] * 10 : 0) + (*p - '0');
            digits[k] = true;
            if (v[k] > RE_MAX_REPEAT) {
                re_bad(MP_ERROR_TEXT("regex: repeat count over 255"));
            }
        } else {
            return NULL;
        }
    }
    if (p >= end || (!digits[0] && !digits[1])) {
        return NULL;
    }
    *min = v[0];
    *max = k ? v[1] : v[0];
    if (*max >= 0 && *max < *min) {
        re_bad(MP_ERROR_TEXT("regex: min repeat over max"));
    }
    return p + 1;
}

// One [...] class.  Returns the position after the ']'.
STATIC const char *re_class(vstr_t *out, const char *p, const char *end, bool text) {
    vstr_add_byte(out, *p++);
    if (p < end && *p == '^') {
        vstr_add_byte(out, *p++);
    }
    for (bool first = true;; first = false) {
        if (p >= end) {
            re_bad(MP_ERROR_TEXT("regex: missing ]"));
        }
        if (*p == ']' && !first) {
            vstr_add_byte(out, ']');
            return p + 1;
        }
        // lo or lo-hi
        char c[2];
        int n = 0;
        for (; n < 2; n++) {
            if (p >= end) {
                re_bad(MP_ERROR_TEXT("regex: missing ]"));
            }
            c[n] = *p++;
            if (c[n] == 0) {
                re_bad(MP_ERROR_TEXT("regex: NUL in pattern"));
            }
            if (c[n] == '\\') {
                if (p >= end) {
                    re_bad(MP_ERROR_TEXT("regex: missing ]"));
                }
                if (is_named_class(*p)) {
                    if (n == 1) {
                        re_bad(MP_ERROR_TEXT("regex: bad character range"));
                    }
                    vstr_add_byte(out, '\\');
                    vstr_add_byte(out, *p++);
                    break;
                }
                c[n] = re_escape_char(*p++);
            }
            if (text && ((byte)c[n] & 0x80)) {
                // the engine compares bytes: half a character would match
                re_bad(MP_ERROR_TEXT("regex: non-ASCII in [], use (?:a|b)"));
            }
            if (n == 0 && p + 1 < end && p[0] == '-' && p[1] != ']') {
                p++;
                continue;
            }
            n++;
            break;
        }
        if (n == 0) {
            continue; // named class, written above
        }
        char lo = c[0], hi = c[n - 1];
        if ((byte)lo > (byte)hi) {
            re_bad(MP_ERROR_TEXT("regex: bad character range"));
        }
        // re1.5 takes the end of a range as it stands, with no escape, so '\'
        // there is one plain byte; ']' and '\' at the start need theirs.
        if (lo == '\\' || lo == ']' || lo == '-' || lo == '^') {
            vstr_add_byte(out, '\\');
        }
        vstr_add_byte(out, lo);
        // Always a range: a lone character may be followed by '-'.
        if (hi == ']') {
            // "x-]" would close the class: write x-\ and ']' by itself
            if (lo != hi) {
                if (lo != '\\') {
                    vstr_add_str(out, "-\\");
                }
                vstr_add_str(out, "\\]");
            }
        } else if (lo != hi) {
            vstr_add_byte(out, '-');
            vstr_add_byte(out, hi);
        }
    }
}

STATIC void re_translate(vstr_t *out, const char *p, size_t len, bool text) {
    const char *end = p + len;
    struct { size_t start; int groups; } open[RE_MAX_DEPTH];
    int depth = 0;
    int groups = 0;
    bool atom = false;      // out[atom_start..] can be repeated
    bool atom_captures = false;
    size_t atom_start = 0;

    while (p < end) {
        if (out->len > RE_MAX_PATTERN) {
            re_bad(MP_ERROR_TEXT("regex: pattern too long"));
        }
        char c = *p;
        int min, max;
        const char *after = NULL;
        if (c == 0) {
            re_bad(MP_ERROR_TEXT("regex: NUL in pattern"));
        } else if (c == '(') {
            bool capture = true;
            if (p + 1 < end && p[1] == '?') {
                if (p + 2 >= end || p[2] != ':') {
                    re_bad(MP_ERROR_TEXT("regex: unsupported (?...)"));
                }
                capture = false;
            }
            if (depth == RE_MAX_DEPTH) {
                re_bad(MP_ERROR_TEXT("regex: groups nested too deep"));
            }
            open[depth].start = out->len;
            open[depth].groups = groups;
            depth++;
            groups += capture;
            vstr_add_strn(out, p, capture ? 1 : 3);
            p += capture ? 1 : 3;
            atom = false;
        } else if (c == ')') {
            if (depth == 0) {
                re_bad(MP_ERROR_TEXT("regex: unbalanced )"));
            }
            depth--;
            vstr_add_byte(out, c);
            p++;
            atom = true;
            atom_start = open[depth].start;
            atom_captures = groups != open[depth].groups;
        } else if (c == '|' || c == '^' || c == '$') {
            vstr_add_byte(out, c);
            p++;
            atom = false;
        } else if (is_quantifier(p, end) || (c == '{' && (after = re_braces(p, end, &min, &max)) != NULL)) {
            if (!atom) {
                re_bad(MP_ERROR_TEXT("regex: nothing to repeat"));
            }
            atom = false;
            if (c != '{') {
                vstr_add_byte(out, c);
                p++;
                if (p < end && *p == '?') {
                    vstr_add_byte(out, *p++);
                }
                continue;
            }
            p = after;
            bool lazy = p < end && *p == '?';
            p += lazy;
            if (min == 1 && max == 1) {
                continue;
            }
            if (atom_captures) {
                // every copy would be a group with a number of its own
                re_bad(MP_ERROR_TEXT("regex: {} after a (group), use (?:...)"));
            }
            size_t n = out->len - atom_start;
            char *one = m_new(char, n);
            memcpy(one, out->buf + atom_start, n);
            out->len = atom_start;
            // x{2,4} -> xx(?:x(?:x)?)?   x{2,} -> xxx*   Nested, because
            // x?x? would try every way to skip one: 2^n of them on a miss.
            int copies = max < 0 ? min + 1 : max;
            for (int i = 0; i < copies; i++) {
                if (out->len > RE_MAX_PATTERN) {
                    re_bad(MP_ERROR_TEXT("regex: pattern too long"));
                }
                if (max >= 0 && i >= min) {
                    vstr_add_str(out, "(?:");
                }
                vstr_add_strn(out, one, n);
            }
            if (max < 0) {
                vstr_add_str(out, lazy ? "*?" : "*");
            }
            for (int i = min; i < max; i++) {
                vstr_add_str(out, lazy ? ")??" : ")?");
            }
            m_del(char, one, n);
        } else {
            // one character or class
            atom = true;
            atom_captures = false;
            atom_start = out->len;
            if (c == '[') {
                p = re_class(out, p, end, text);
            } else if (c == '\\') {
                if (++p >= end) {
                    re_bad(MP_ERROR_TEXT("regex: \\ at the end"));
                }
                if (is_named_class(*p)) {
                    vstr_add_byte(out, '\\');
                    vstr_add_byte(out, *p++);
                } else if ((byte)*p & 0x80) {
                    continue; // an escaped non-ASCII character is itself
                } else {
                    char e = re_escape_char(*p++);
                    if ((byte)e >= ' ') {
                        vstr_add_byte(out, '\\');
                    }
                    vstr_add_byte(out, e);
                }
            } else if (text && ((byte)c & 0x80)) {
                // all bytes of one character, so that é+ repeats the é
                vstr_add_str(out, "(?:");
                do {
                    vstr_add_byte(out, *p++);
                } while (p < end && UTF8_IS_CONT((byte)*p));
                vstr_add_byte(out, ')');
            } else {
                vstr_add_byte(out, c);
                p++;
            }
        }
    }
    if (depth != 0) {
        re_bad(MP_ERROR_TEXT("regex: missing )"));
    }
    if (out->len > RE_MAX_PATTERN) {
        re_bad(MP_ERROR_TEXT("regex: pattern too long"));
    }
}

STATIC nx_re_obj_t *re_compile_obj(mp_obj_t pattern) {
    size_t len;
    const char *src = mp_obj_str_get_data(pattern, &len);
    vstr_t v;
    vstr_init(&v, len + 16);
    re_translate(&v, src, len, mp_obj_is_str(pattern));
    const char *re = vstr_null_terminated_str(&v);
    int size = re1_5_sizecode(re);
    nx_re_obj_t *o = NULL;
    if (size >= 0) {
        o = mp_obj_malloc_var(nx_re_obj_t, char, size, &nx_re_type);
        o->pattern = pattern;
        if (re1_5_compilecode(&o->prog, re) != 0) {
            o = NULL;
        }
    }
    vstr_clear(&v);
    if (o == NULL) {
        // a jump over more than 127 bytes of code, or more than 63 groups
        re_bad(MP_ERROR_TEXT("regex: pattern too complex"));
    }
    return o;
}

STATIC nx_re_obj_t *re_get(mp_obj_t pattern) {
    if (mp_obj_is_type(pattern, &nx_re_type)) {
        return MP_OBJ_TO_PTR(pattern);
    }
    return re_compile_obj(pattern);
}

// ─── Matcher ─────────────────────────────────────────────────────────────────

typedef struct _nx_subject_t {
    const char *begin;
    const char *end;
    const char **caps;
    int ncaps;
    bool text;          // str: a character is one or more bytes
    bool full;          // fullmatch(): the match must reach the end
    const char *not_empty_at;   // an empty match here was already given out
} nx_subject_t;

STATIC void re_step(void) {
    static unsigned int steps;
    mp_stack_check();
    if ((++steps & 0x3ffu) == 0) {
        nexusai_vm_hook_c();
        mp_handle_pending(true);
    }
}

STATIC const char *re_next(const nx_subject_t *in, const char *sp) {
    sp++;
    if (in->text) {
        while (sp < in->end && UTF8_IS_CONT((byte)*sp)) {
            sp++;
        }
    }
    return sp;
}

// Loops that are being tried, newest first: which one, and where in the text.
// A loop met again at the same place consumed nothing in its last round, so
// it is left; re1.5 goes round (a*)* for ever.
typedef struct _nx_loop_t {
    const struct _nx_loop_t *up;
    const char *pc;
    const char *sp;
} nx_loop_t;

STATIC bool loop_seen(const nx_loop_t *l, const char *pc, const char *sp) {
    for (; l != NULL && l->sp == sp; l = l->up) {
        if (l->pc == pc) {
            return true;
        }
    }
    return false;
}

// Does the split at `pc` with the exit `exit` belong to x* (which ends in a
// jump back to it), and not to x? or a|b?
STATIC bool is_star(const char *pc, const char *exit) {
    return exit > pc && exit[-2] == Jmp && exit + (signed char)exit[-1] == pc;
}

// One character against the instruction at *pc; both move past it.
STATIC bool re_char(const char **pc_io, const char **sp_io, const nx_subject_t *in) {
    const char *pc = *pc_io;
    const char *sp = *sp_io;
    if (sp >= in->end) {
        return false;
    }
    switch (*pc++) {
        case Char:
            if (*sp != *pc++) {
                return false;
            }
            sp++;
            break;
        case Any:
            if (*sp == '\n') {
                return false;
            }
            sp = re_next(in, sp);
            break;
        case NamedClass:
            if (!_re1_5_namedclassmatch(pc++, sp)) {
                return false;
            }
            sp = re_next(in, sp);
            break;
        default: // Class, ClassNot
            if (!_re1_5_classmatch(pc, sp)) {
                return false;
            }
            pc += *(const unsigned char *)pc * 2 + 1;
            sp = re_next(in, sp);
            break;
    }
    *pc_io = pc;
    *sp_io = sp;
    return true;
}

// Is the loop body [body, end) one instruction that takes one character?
STATIC bool is_one_char(const char *body, const char *end) {
    switch (*body) {
        case Any:
            return body + 1 == end;
        case Char:
        case NamedClass:
            return body + 2 == end;
        case Class:
        case ClassNot:
            return body + 2 + *(const unsigned char *)(body + 1) * 2 == end;
        default:
            return false;
    }
}

STATIC bool re_run(const char *pc, const char *sp, const nx_subject_t *in, const nx_loop_t *loops) {
    nx_loop_t own = { NULL, NULL, NULL };   // the lazy loop this call goes round itself
    re_step();
    for (;;) {
        if (inst_is_consumer(*pc)) {
            if (!re_char(&pc, &sp, in)) {
                return false;
            }
            continue;
        }
        int off;
        switch (*pc++) {
            case Match:
                return !(in->full && sp != in->end)
                       && !(sp == in->not_empty_at && sp == in->caps[0]);
            case Jmp:
                off = (signed char)*pc++;
                pc += off;
                continue;
            case Split:
            case RSplit: {
                const char *split = pc - 1;
                bool here_first = *split == Split;
                off = (signed char)*pc++;
                const char *there = pc + off;
                bool star = is_star(split, there);
                if (!star && off >= 0) {
                    // x? or a|b
                    if (re_run(here_first ? pc : there, sp, in, loops)) {
                        return true;
                    }
                    pc = here_first ? there : pc;
                    continue;
                }
                const char *body = star ? pc : there;
                const char *exit = star ? there : pc;
                bool greedy = (body == pc) == here_first;
                bool seen = loop_seen(loops, split, sp);
                if (greedy && is_one_char(body, star ? exit - 2 : split)) {
                    // a*, [^,]+, .* : take all there is, then give back one
                    // at a time; no recursion per character
                    const char *first = sp;
                    for (const char *b = body; re_char(&b, &sp, in); b = body) {
                    }
                    for (; sp > first; sp--) {
                        if (in->text && sp < in->end && UTF8_IS_CONT((byte)*sp)) {
                            continue; // inside a character
                        }
                        if (re_run(exit, sp, in, loops)) {
                            return true;
                        }
                    }
                    pc = exit;
                    continue;
                }
                if (greedy) {
                    nx_loop_t l = { loops, split, sp };
                    if (!seen && re_run(body, sp, in, &l)) {
                        return true;
                    }
                    pc = exit;
                    continue;
                }
                if (re_run(exit, sp, in, loops)) {
                    return true;
                }
                if (seen) {
                    return false;
                }
                if (own.sp == sp) {
                    // a second lazy loop at the same place
                    nx_loop_t l = { loops, split, sp };
                    return re_run(body, sp, in, &l);
                }
                if (own.sp == NULL) {
                    own.up = loops;
                    loops = &own;
                }
                own.pc = split;
                own.sp = sp;
                pc = body;
                continue;
            }
            case Save: {
                off = (unsigned char)*pc++;
                if (off >= in->ncaps) {
                    continue;
                }
                const char *old = in->caps[off];
                in->caps[off] = sp;
                if (re_run(pc, sp, in, loops)) {
                    return true;
                }
                in->caps[off] = old;
                return false;
            }
            case Bol:
                if (sp != in->begin) {
                    return false;
                }
                continue;
            case Eol:
                if (sp != in->end && !(sp + 1 == in->end && *sp == '\n')) {
                    return false;
                }
                continue;
            default:
                mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("regex: bad code"));
        }
    }
}

typedef enum { RE_AT, RE_FROM, RE_FULL } nx_how_t;

// A match AT byte `pos`, FROM there on, or one that covers the FULL text.
STATIC nx_match_obj_t *re_exec(nx_re_obj_t *re, mp_obj_t str, size_t pos, nx_how_t how, bool not_empty) {
    if (mp_obj_is_str(str) != mp_obj_is_str(re->pattern)) {
        mp_raise_TypeError(MP_ERROR_TEXT("regex: str and bytes mixed"));
    }
    nx_subject_t in;
    size_t len;
    in.begin = mp_obj_str_get_data(str, &len);
    in.end = in.begin + len;
    in.text = mp_obj_is_str(str);
    in.full = how == RE_FULL;
    in.not_empty_at = not_empty ? in.begin + pos : NULL;
    size_t num = re->prog.sub + 1;
    nx_match_obj_t *m = mp_obj_malloc_var(nx_match_obj_t, const char *, num * 2, &nx_match_type);
    m->str = str;
    m->num = num;
    memset(m->caps, 0, num * 2 * sizeof(m->caps[0]));
    in.caps = m->caps;
    in.ncaps = num * 2;
    for (const char *sp = in.begin + pos;; sp = re_next(&in, sp)) {
        // past the ".*?" re1.5 puts in front for a search: '.' stops at \n
        if (re_run(re->prog.insts + NON_ANCHORED_PREFIX, sp, &in, NULL)) {
            return m;
        }
        if (how != RE_FROM || sp >= in.end) {
            return NULL;
        }
    }
}

// ─── All matches, one after the other ────────────────────────────────────────

typedef struct _nx_scan_t {
    mp_obj_base_t base;
    mp_fun_1_t iternext;    // finditer() hands this object out as an iterator
    nx_re_obj_t *re;
    mp_obj_t str;
    size_t pos;
    bool empty;             // the last match was empty: the next one at pos may not be
    bool done;
} nx_scan_t;

STATIC void scan_init(nx_scan_t *s, mp_obj_t pattern, mp_obj_t str) {
    s->re = re_get(pattern);
    s->str = str;
    s->pos = 0;
    s->empty = false;
    s->done = false;
}

STATIC nx_match_obj_t *scan_next(nx_scan_t *s) {
    if (s->done) {
        return NULL;
    }
    nx_match_obj_t *m = re_exec(s->re, s->str, s->pos, RE_FROM, s->empty);
    if (m == NULL) {
        s->done = true;
        return NULL;
    }
    size_t len;
    s->pos = m->caps[1] - mp_obj_str_get_data(s->str, &len);
    s->empty = m->caps[0] == m->caps[1];
    return m;
}

// ─── Match objects ───────────────────────────────────────────────────────────

STATIC mp_obj_t match_text(nx_match_obj_t *m, size_t i) {
    const char *start = m->caps[i * 2];
    if (start == NULL || m->caps[i * 2 + 1] == NULL) {
        return mp_const_none;
    }
    return mp_obj_new_str_of_type(mp_obj_get_type(m->str), (const byte *)start, m->caps[i * 2 + 1] - start);
}

STATIC size_t match_index(nx_match_obj_t *m, mp_obj_t no) {
    mp_int_t i = mp_obj_get_int(no);
    if (i < 0 || (size_t)i >= m->num) {
        mp_raise_msg(&mp_type_IndexError, MP_ERROR_TEXT("no such group"));
    }
    return i;
}

STATIC mp_obj_t match_group(size_t n_args, const mp_obj_t *args) {
    nx_match_obj_t *m = MP_OBJ_TO_PTR(args[0]);
    if (n_args == 1) {
        return match_text(m, 0);
    }
    if (n_args == 2) {
        return match_text(m, match_index(m, args[1]));
    }
    mp_obj_tuple_t *t = MP_OBJ_TO_PTR(mp_obj_new_tuple(n_args - 1, NULL));
    for (size_t i = 1; i < n_args; i++) {
        t->items[i - 1] = match_text(m, match_index(m, args[i]));
    }
    return MP_OBJ_FROM_PTR(t);
}
STATIC MP_DEFINE_CONST_FUN_OBJ_VAR(match_group_obj, 1, match_group);

STATIC mp_obj_t match_groups(mp_obj_t self_in) {
    nx_match_obj_t *m = MP_OBJ_TO_PTR(self_in);
    mp_obj_tuple_t *t = MP_OBJ_TO_PTR(mp_obj_new_tuple(m->num - 1, NULL));
    for (size_t i = 1; i < m->num; i++) {
        t->items[i - 1] = match_text(m, i);
    }
    return MP_OBJ_FROM_PTR(t);
}
STATIC MP_DEFINE_CONST_FUN_OBJ_1(match_groups_obj, match_groups);

STATIC mp_obj_t match_pos(size_t n_args, const mp_obj_t *args, int side) {
    nx_match_obj_t *m = MP_OBJ_TO_PTR(args[0]);
    const char *p = m->caps[(n_args == 2 ? match_index(m, args[1]) : 0) * 2 + side];
    if (p == NULL) {
        return MP_OBJ_NEW_SMALL_INT(-1);
    }
    size_t len;
    const char *begin = mp_obj_str_get_data(m->str, &len);
    #if MICROPY_PY_BUILTINS_STR_UNICODE
    if (mp_obj_is_str(m->str)) {
        return MP_OBJ_NEW_SMALL_INT(utf8_ptr_to_index((const byte *)begin, (const byte *)p));
    }
    #endif
    // This port counts str positions in bytes: len("é") is 2, so s[a:b] fits.
    return MP_OBJ_NEW_SMALL_INT(p - begin);
}

STATIC mp_obj_t match_start(size_t n_args, const mp_obj_t *args) {
    return match_pos(n_args, args, 0);
}
STATIC MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(match_start_obj, 1, 2, match_start);

STATIC mp_obj_t match_end(size_t n_args, const mp_obj_t *args) {
    return match_pos(n_args, args, 1);
}
STATIC MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(match_end_obj, 1, 2, match_end);

STATIC mp_obj_t match_span(size_t n_args, const mp_obj_t *args) {
    mp_obj_t span[2] = { match_pos(n_args, args, 0), match_pos(n_args, args, 1) };
    return mp_obj_new_tuple(2, span);
}
STATIC MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(match_span_obj, 1, 2, match_span);

STATIC mp_obj_t match_subscr(mp_obj_t self_in, mp_obj_t index, mp_obj_t value) {
    if (value != MP_OBJ_SENTINEL) {
        return MP_OBJ_NULL; // read-only
    }
    nx_match_obj_t *m = MP_OBJ_TO_PTR(self_in);
    return match_text(m, match_index(m, index));
}

STATIC void match_print(const mp_print_t *print, mp_obj_t self_in, mp_print_kind_t kind) {
    (void)kind;
    nx_match_obj_t *m = MP_OBJ_TO_PTR(self_in);
    mp_printf(print, "<match num=%d>", (int)m->num);
}

STATIC const mp_rom_map_elem_t match_locals_dict_table[] = {
    { MP_ROM_QSTR(MP_QSTR_group), MP_ROM_PTR(&match_group_obj) },
    { MP_ROM_QSTR(MP_QSTR_groups), MP_ROM_PTR(&match_groups_obj) },
    { MP_ROM_QSTR(MP_QSTR_span), MP_ROM_PTR(&match_span_obj) },
    { MP_ROM_QSTR(MP_QSTR_start), MP_ROM_PTR(&match_start_obj) },
    { MP_ROM_QSTR(MP_QSTR_end), MP_ROM_PTR(&match_end_obj) },
};
STATIC MP_DEFINE_CONST_DICT(match_locals_dict, match_locals_dict_table);

STATIC MP_DEFINE_CONST_OBJ_TYPE(
    nx_match_type,
    MP_QSTR_match,
    MP_TYPE_FLAG_NONE,
    print, match_print,
    subscr, match_subscr,
    locals_dict, &match_locals_dict
    );

// ─── Functions; args[0] is a pattern text or a compiled pattern ──────────────

STATIC mp_obj_t match_or_none(nx_match_obj_t *m) {
    return m == NULL ? mp_const_none : MP_OBJ_FROM_PTR(m);
}

STATIC mp_obj_t re_match(mp_obj_t re, mp_obj_t str) {
    return match_or_none(re_exec(re_get(re), str, 0, RE_AT, false));
}
STATIC MP_DEFINE_CONST_FUN_OBJ_2(re_match_obj, re_match);

STATIC mp_obj_t re_search(mp_obj_t re, mp_obj_t str) {
    return match_or_none(re_exec(re_get(re), str, 0, RE_FROM, false));
}
STATIC MP_DEFINE_CONST_FUN_OBJ_2(re_search_obj, re_search);

STATIC mp_obj_t re_fullmatch(mp_obj_t re, mp_obj_t str) {
    return match_or_none(re_exec(re_get(re), str, 0, RE_FULL, false));
}
STATIC MP_DEFINE_CONST_FUN_OBJ_2(re_fullmatch_obj, re_fullmatch);

STATIC mp_obj_t finditer_next(mp_obj_t self_in) {
    nx_match_obj_t *m = scan_next(MP_OBJ_TO_PTR(self_in));
    return m == NULL ? MP_OBJ_STOP_ITERATION : MP_OBJ_FROM_PTR(m);
}

STATIC mp_obj_t re_finditer(mp_obj_t re, mp_obj_t str) {
    nx_scan_t *s = mp_obj_malloc(nx_scan_t, &mp_type_polymorph_iter);
    s->iternext = finditer_next;
    scan_init(s, re, str);
    return MP_OBJ_FROM_PTR(s);
}
STATIC MP_DEFINE_CONST_FUN_OBJ_2(re_finditer_obj, re_finditer);

// As in Python: the matches, or group 1, or a tuple of the groups.  A group
// that took no part is an empty string here, not None.
STATIC mp_obj_t re_findall(mp_obj_t re, mp_obj_t str) {
    nx_scan_t s;
    scan_init(&s, re, str);
    mp_obj_t list = mp_obj_new_list(0, NULL);
    for (nx_match_obj_t *m; (m = scan_next(&s)) != NULL;) {
        for (size_t i = 0; i < m->num * 2; i++) {
            if (m->caps[i] == NULL) {
                m->caps[i] = m->caps[0];
            }
        }
        mp_obj_list_append(list, m->num <= 2 ? match_text(m, m->num - 1) : match_groups(MP_OBJ_FROM_PTR(m)));
    }
    return list;
}
STATIC MP_DEFINE_CONST_FUN_OBJ_2(re_findall_obj, re_findall);

STATIC mp_obj_t re_split(size_t n_args, const mp_obj_t *pos_args, mp_map_t *kw_args) {
    static const mp_arg_t allowed[] = {
        { MP_QSTR_maxsplit, MP_ARG_INT, {.u_int = 0} },
    };
    mp_arg_val_t arg[1];
    mp_arg_parse_all(n_args - 2, pos_args + 2, kw_args, 1, allowed, arg);
    mp_int_t left = arg[0].u_int;
    mp_obj_t str = pos_args[1];
    nx_scan_t s;
    scan_init(&s, pos_args[0], str);
    size_t len;
    const char *last = mp_obj_str_get_data(str, &len);
    const char *end = last + len;
    const mp_obj_type_t *type = mp_obj_get_type(str);
    mp_obj_t list = mp_obj_new_list(0, NULL);
    for (nx_match_obj_t *m; left >= 0 && (m = scan_next(&s)) != NULL;) {
        mp_obj_list_append(list, mp_obj_new_str_of_type(type, (const byte *)last, m->caps[0] - last));
        for (size_t i = 1; i < m->num; i++) {
            mp_obj_list_append(list, match_text(m, i));
        }
        last = m->caps[1];
        if (left > 0 && --left == 0) {
            break;
        }
    }
    mp_obj_list_append(list, mp_obj_new_str_of_type(type, (const byte *)last, end - last));
    return list;
}
STATIC MP_DEFINE_CONST_FUN_OBJ_KW(re_split_obj, 2, re_split);

// Replacement text: \1, \g<1>, \\, \n, \t, \r.
STATIC void sub_template(vstr_t *out, nx_match_obj_t *m, const char *p, size_t len) {
    const char *end = p + len;
    while (p < end) {
        if (*p != '\\') {
            vstr_add_byte(out, *p++);
            continue;
        }
        if (++p >= end) {
            re_bad(MP_ERROR_TEXT("regex: bad replacement"));
        }
        bool named = *p == 'g';
        if (named || (*p >= '0' && *p <= '9')) {
            if (named && (++p >= end || *p++ != '<')) {
                re_bad(MP_ERROR_TEXT("regex: bad replacement"));
            }
            size_t no = 0;
            const char *digits = p;
            while (p < end && *p >= '0' && *p <= '9' && p - digits < (named ? 3 : 2)) {
                no = no * 10 + (*p++ - '0');
            }
            if (p == digits || (named && (p >= end || *p++ != '>'))) {
                re_bad(MP_ERROR_TEXT("regex: bad replacement"));
            }
            if (no >= m->num) {
                mp_raise_msg(&mp_type_IndexError, MP_ERROR_TEXT("no such group"));
            }
            if (m->caps[no * 2] != NULL) {
                vstr_add_strn(out, m->caps[no * 2], m->caps[no * 2 + 1] - m->caps[no * 2]);
            }
        } else {
            char c = *p++;
            if (c != '\\' && !unichar_isalpha((byte)c)) {
                vstr_add_byte(out, '\\'); // "\." stays as it is
            }
            vstr_add_byte(out, c == '\\' || !unichar_isalpha((byte)c) ? c : re_escape_char(c));
        }
    }
}

STATIC mp_obj_t re_sub(size_t n_args, const mp_obj_t *pos_args, mp_map_t *kw_args) {
    static const mp_arg_t allowed[] = {
        { MP_QSTR_count, MP_ARG_INT, {.u_int = 0} },
    };
    mp_arg_val_t arg[1];
    mp_arg_parse_all(n_args - 3, pos_args + 3, kw_args, 1, allowed, arg);
    mp_int_t left = arg[0].u_int;
    mp_obj_t repl = pos_args[1];
    mp_obj_t str = pos_args[2];
    bool call = mp_obj_is_callable(repl);
    nx_scan_t s;
    scan_init(&s, pos_args[0], str);
    size_t len;
    const char *last = mp_obj_str_get_data(str, &len);
    const char *end = last + len;
    vstr_t out;
    vstr_init(&out, len + 1);
    for (nx_match_obj_t *m; left >= 0 && (m = scan_next(&s)) != NULL;) {
        vstr_add_strn(&out, last, m->caps[0] - last);
        // Every match is an object of its own, so a callback may keep it.
        mp_obj_t with = call ? mp_call_function_1(repl, MP_OBJ_FROM_PTR(m)) : repl;
        size_t n;
        const char *text = mp_obj_str_get_data(with, &n);
        if (mp_obj_is_str(with) != mp_obj_is_str(str)) {
            mp_raise_TypeError(MP_ERROR_TEXT("regex: str and bytes mixed"));
        }
        if (call) {
            vstr_add_strn(&out, text, n);
        } else {
            sub_template(&out, m, text, n);
        }
        last = m->caps[1];
        if (left > 0 && --left == 0) {
            break;
        }
    }
    vstr_add_strn(&out, last, end - last);
    return mp_obj_is_str(str) ? mp_obj_new_str_from_utf8_vstr(&out) : mp_obj_new_bytes_from_vstr(&out);
}
STATIC MP_DEFINE_CONST_FUN_OBJ_KW(re_sub_obj, 3, re_sub);

STATIC mp_obj_t re_escape(mp_obj_t text) {
    size_t len;
    const char *p = mp_obj_str_get_data(text, &len);
    vstr_t v;
    vstr_init(&v, len + 8);
    for (; len > 0; len--, p++) {
        if (*p != 0 && strchr("\\.^$*+?{}[]()|-#&~ \t\n\r\f\v", *p) != NULL) {
            vstr_add_byte(&v, '\\');
        }
        vstr_add_byte(&v, *p);
    }
    return mp_obj_is_str(text) ? mp_obj_new_str_from_utf8_vstr(&v) : mp_obj_new_bytes_from_vstr(&v);
}
STATIC MP_DEFINE_CONST_FUN_OBJ_1(re_escape_obj, re_escape);

STATIC mp_obj_t re_compile(mp_obj_t pattern) {
    return MP_OBJ_FROM_PTR(re_get(pattern));
}
STATIC MP_DEFINE_CONST_FUN_OBJ_1(re_compile_obj_fun, re_compile);

STATIC void re_print(const mp_print_t *print, mp_obj_t self_in, mp_print_kind_t kind) {
    (void)kind;
    nx_re_obj_t *self = MP_OBJ_TO_PTR(self_in);
    mp_print_str(print, "re.compile(");
    mp_obj_print_helper(print, self->pattern, PRINT_REPR);
    mp_print_str(print, ")");
}

#define RE_COMMON_ENTRIES \
    { MP_ROM_QSTR(MP_QSTR_match), MP_ROM_PTR(&re_match_obj) }, \
    { MP_ROM_QSTR(MP_QSTR_search), MP_ROM_PTR(&re_search_obj) }, \
    { MP_ROM_QSTR(MP_QSTR_fullmatch), MP_ROM_PTR(&re_fullmatch_obj) }, \
    { MP_ROM_QSTR(MP_QSTR_findall), MP_ROM_PTR(&re_findall_obj) }, \
    { MP_ROM_QSTR(MP_QSTR_finditer), MP_ROM_PTR(&re_finditer_obj) }, \
    { MP_ROM_QSTR(MP_QSTR_split), MP_ROM_PTR(&re_split_obj) }, \
    { MP_ROM_QSTR(MP_QSTR_sub), MP_ROM_PTR(&re_sub_obj) }

STATIC const mp_rom_map_elem_t re_locals_dict_table[] = {
    RE_COMMON_ENTRIES,
};
STATIC MP_DEFINE_CONST_DICT(re_locals_dict, re_locals_dict_table);

STATIC MP_DEFINE_CONST_OBJ_TYPE(
    nx_re_type,
    MP_QSTR_re,
    MP_TYPE_FLAG_NONE,
    print, re_print,
    locals_dict, &re_locals_dict
    );

STATIC const mp_rom_map_elem_t mp_module_re_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR_re) },
    { MP_ROM_QSTR(MP_QSTR_compile), MP_ROM_PTR(&re_compile_obj_fun) },
    { MP_ROM_QSTR(MP_QSTR_escape), MP_ROM_PTR(&re_escape_obj) },
    RE_COMMON_ENTRIES,
};
STATIC MP_DEFINE_CONST_DICT(mp_module_re_globals, mp_module_re_globals_table);

const mp_obj_module_t mp_module_re = {
    .base = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&mp_module_re_globals,
};
MP_REGISTER_EXTENSIBLE_MODULE(MP_QSTR_re, mp_module_re);

// The compiler and the class tests, unmodified.
#include "lib/re1.5/compilecode.c"
#include "lib/re1.5/charclass.c"
