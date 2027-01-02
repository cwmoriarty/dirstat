/*
 * DirStat Classic — Portable Win32 Disk Space Analyzer (Windows XP SP3 to Windows 11)
 *
 * Pure Win32 C99 implementation with zero CRT (no UCRT / no MSVCRT / no WebView2),
 * zero Windows Registry writes, automatic \\?\ long-path handling, reparse-point &
 * cloud-placeholder safety, NTFS hardlink dedupe, Per-Monitor HiDPI, keyboard &
 * context-menu UX, and zero-flicker GDI Sunburst & Cushion Treemap.
 */

#undef _WIN32_WINNT
#define _WIN32_WINNT 0x0501
#undef WINVER
#define WINVER 0x0501
#define UNICODE
#define _UNICODE
#define WIN32_LEAN_AND_MEAN

#include <windows.h>
#include <commctrl.h>
#include <objbase.h>
#include <shellapi.h>
#include <shlobj.h>
#include <stdint.h>

#include "layout.h"

#ifndef FILE_ATTRIBUTE_RECALL_ON_OPEN
#define FILE_ATTRIBUTE_RECALL_ON_OPEN 0x00040000
#endif
#ifndef FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
#define FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS 0x00400000
#endif
#ifndef FILE_FLAG_OPEN_REPARSE_POINT
#define FILE_FLAG_OPEN_REPARSE_POINT 0x00200000
#endif
#ifndef WM_DPICHANGED
#define WM_DPICHANGED 0x02E0
#endif
#ifndef EM_SETCUEBANNER
#define EM_SETCUEBANNER 0x1501
#endif
#ifndef HDF_SORTUP
#define HDF_SORTUP 0x0400
#endif
#ifndef HDF_SORTDOWN
#define HDF_SORTDOWN 0x0200
#endif
#ifndef COINIT_APARTMENTTHREADED
#define COINIT_APARTMENTTHREADED 0x2
#endif
#ifndef COINIT_DISABLE_OLE1DDE
#define COINIT_DISABLE_OLE1DDE 0x4
#endif
#ifndef LVS_EX_DOUBLEBUFFER
#define LVS_EX_DOUBLEBUFFER 0x00010000
#endif
#ifndef LVSICF_NOINVALIDATEALL
#define LVSICF_NOINVALIDATEALL 0x00000001
#endif
#ifndef LVSICF_NOSCROLL
#define LVSICF_NOSCROLL 0x00000002
#endif
#ifndef PBS_SMOOTH
#define PBS_SMOOTH 0x01
#endif
#ifndef PBS_MARQUEE
#define PBS_MARQUEE 0x08
#endif
#ifndef PBM_SETPOS
#define PBM_SETPOS (WM_USER + 2)
#endif
#ifndef PBM_SETRANGE32
#define PBM_SETRANGE32 (WM_USER + 6)
#endif
#ifndef PBM_SETMARQUEE
#define PBM_SETMARQUEE (WM_USER + 10)
#endif
#ifndef SB_SETPARTS
#define SB_SETPARTS (WM_USER + 4)
#endif
#ifndef SB_GETRECT
#define SB_GETRECT (WM_USER + 10)
#endif
#ifndef IDI_APP_ICON
#define IDI_APP_ICON 1
#endif

/* Compile-time ABI assertions for XP-safe 32-bit pointer InterlockedExchange & UTF-16 WCHAR */
typedef char ds_static_assert_ptr32[(sizeof(void *) == sizeof(LONG)) ? 1 : -1];
typedef char ds_static_assert_wchar16[(sizeof(WCHAR) == sizeof(uint16_t)) ? 1 : -1];

/* ============================================================================
 * Zero-CRT compiler intrinsics & x86 Windows stack guard-page probes
 * ============================================================================ */

#if defined(__i386__)
/*
 * Windows commits stack memory lazily via a single 4 KiB PAGE_GUARD page.
 * Any stack allocation >= 4096 bytes must probe every 4096-byte page downward
 * so the kernel commits guard pages instead of raising 0xC0000005.
 *
 * - __alloca / ___chkstk / __chkstk (LLVM x86-windows-gnu & MSVC ABI):
 *   Input: %eax = bytes to allocate. Adjusts %esp down by %eax, probes every
 *   4096-byte page, preserves %ecx, %edx, and all callee-saved registers.
 * - ___chkstk_ms (GCC / MinGW-w64 ABI):
 *   Input: %eax = bytes to probe. Probes every 4096-byte page without modifying
 *   %esp, %eax, %ecx, or any other GPR.
 */
__asm__(
    ".text\n"
    ".globl __alloca\n"
    ".globl ___chkstk\n"
    ".globl __chkstk\n"
    "__alloca:\n"
    "___chkstk:\n"
    "__chkstk:\n"
    "    pushl %ecx\n"
    "    leal 8(%esp), %ecx\n"
    "    cmpl $0x1000, %eax\n"
    "    jb 2f\n"
    "1:\n"
    "    subl $0x1000, %ecx\n"
    "    testl %eax, (%ecx)\n"
    "    subl $0x1000, %eax\n"
    "    cmpl $0x1000, %eax\n"
    "    ja 1b\n"
    "2:\n"
    "    subl %eax, %ecx\n"
    "    testl %eax, (%ecx)\n"
    "    movl 4(%esp), %eax\n"
    "    xchgl %ecx, (%esp)\n"
    "    movl (%esp), %esp\n"
    "    jmp *%eax\n"
    "\n"
    ".globl ___chkstk_ms\n"
    "___chkstk_ms:\n"
    "    pushl %ecx\n"
    "    pushl %eax\n"
    "    cmpl $0x1000, %eax\n"
    "    leal 12(%esp), %ecx\n"
    "    jb 2f\n"
    "1:\n"
    "    subl $0x1000, %ecx\n"
    "    testl %eax, (%ecx)\n"
    "    subl $0x1000, %eax\n"
    "    cmpl $0x1000, %eax\n"
    "    ja 1b\n"
    "2:\n"
    "    subl %eax, %ecx\n"
    "    testl %eax, (%ecx)\n"
    "    popl %eax\n"
    "    popl %ecx\n"
    "    retl\n"
);
#endif

void *__cdecl memset(void *dst, int val, size_t len) {
    unsigned char *p = (unsigned char *)dst;
    while (len--) *p++ = (unsigned char)val;
    return dst;
}

void *__cdecl memcpy(void *dst, const void *src, size_t len) {
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    while (len--) *d++ = *s++;
    return dst;
}

void *__cdecl memmove(void *dst, const void *src, size_t len) {
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    if (d < s) {
        while (len--) *d++ = *s++;
    } else if (d > s) {
        d += len;
        s += len;
        while (len--) *--d = *--s;
    }
    return dst;
}

size_t __cdecl wcslen(const WCHAR *s) {
    size_t n = 0;
    while (s && s[n]) n++;
    return n;
}

uint64_t __cdecl __udivdi3(uint64_t n, uint64_t d) {
    if (d == 0) return 0;
    uint64_t q = 0, r = 0;
    for (int i = 63; i >= 0; i--) {
        r = (r << 1) | ((n >> i) & 1ULL);
        if (r >= d) {
            r -= d;
            q |= (1ULL << i);
        }
    }
    return q;
}

uint64_t __cdecl __umoddi3(uint64_t n, uint64_t d) {
    if (d == 0) return 0;
    uint64_t r = 0;
    for (int i = 63; i >= 0; i--) {
        r = (r << 1) | ((n >> i) & 1ULL);
        if (r >= d) r -= d;
    }
    return r;
}

int _fltused = 1;

/* ============================================================================
 * Overflow-safe Heap Allocator & Wide-String Helpers
 * ============================================================================ */

static HANDLE g_heap = NULL;

static void *ds_alloc(size_t n) {
    if (n == 0) n = 1;
    return HeapAlloc(g_heap, HEAP_ZERO_MEMORY, n);
}

static void *ds_alloc_array(size_t count, size_t elem_size) {
    size_t total = 0;
    if (ds_mul_overflow_size(count, elem_size, &total)) return NULL;
    return ds_alloc(total);
}

static void *ds_realloc(void *p, size_t n) {
    if (n == 0) n = 1;
    return p ? HeapReAlloc(g_heap, HEAP_ZERO_MEMORY, p, n) : HeapAlloc(g_heap, HEAP_ZERO_MEMORY, n);
}

static void *ds_realloc_array(void *p, size_t count, size_t elem_size) {
    size_t total = 0;
    if (ds_mul_overflow_size(count, elem_size, &total)) return NULL;
    return ds_realloc(p, total);
}

static void ds_free(void *p) {
    if (p) HeapFree(g_heap, 0, p);
}

static size_t wlen(const WCHAR *s) {
    size_t n = 0;
    while (s && s[n]) n++;
    return n;
}

static void wcopy(WCHAR *dst, size_t cap, const WCHAR *src) {
    if (!dst || !cap) return;
    size_t i = 0;
    while (src && src[i] && i + 1 < cap) {
        dst[i] = src[i];
        i++;
    }
    dst[i] = 0;
}

static void wcat(WCHAR *dst, size_t cap, const WCHAR *src) {
    if (!dst || !cap || !src) return;
    size_t len = wlen(dst);
    if (len < cap) wcopy(dst + len, cap - len, src);
}

static WCHAR *wdup(const WCHAR *src) {
    if (!src) return NULL;
    size_t l = wlen(src);
    WCHAR *copy = (WCHAR *)ds_alloc_array(l + 1, sizeof(WCHAR));
    if (!copy) return NULL;
    memcpy(copy, src, (l + 1) * sizeof(WCHAR));
    return copy;
}

static WCHAR wlower_ascii(WCHAR c) {
    return (c >= L'A' && c <= L'Z') ? (WCHAR)(c + 32) : c;
}

static int wicmp(const WCHAR *a, const WCHAR *b) {
    if (!a) a = L"";
    if (!b) b = L"";
    while (*a && *b) {
        WCHAR ca = wlower_ascii(*a++);
        WCHAR cb = wlower_ascii(*b++);
        if (ca != cb) return (ca < cb) ? -1 : 1;
    }
    if (*a == *b) return 0;
    return (*a < *b) ? -1 : 1;
}

static int wicontains(const WCHAR *hay, const WCHAR *needle) {
    size_t nl = wlen(needle);
    if (!nl) return 1;
    if (!hay) return 0;
    for (size_t i = 0; hay[i]; i++) {
        size_t j = 0;
        while (j < nl && hay[i + j]) {
            if (wlower_ascii(hay[i + j]) != wlower_ascii(needle[j])) break;
            j++;
        }
        if (j == nl) return 1;
    }
    return 0;
}

static void ascii_to_w(const char *src, WCHAR *out, int cap) {
    if (!out || cap <= 0) return;
    int i = 0;
    while (src && src[i] && i + 1 < cap) {
        out[i] = (WCHAR)(unsigned char)src[i];
        i++;
    }
    out[i] = 0;
}

static void format_bytes_w(uint64_t bytes, WCHAR *out, int cap) {
    char tmp[32];
    ds_format_bytes_ascii(bytes, tmp, (int)sizeof(tmp));
    ascii_to_w(tmp, out, cap);
}

static void format_u32_w(uint32_t val, WCHAR *out, int cap) {
    char tmp[24];
    ds_format_u32_ascii(val, tmp, (int)sizeof(tmp));
    ascii_to_w(tmp, out, cap);
}

/* ============================================================================
 * Control IDs, Context Menu IDs & Custom Messages
 * ============================================================================ */

#define ID_COMBO_DRIVE   101
#define ID_BTN_BROWSE    102
#define ID_BTN_SCAN      103
#define ID_BTN_VIEW      104
#define ID_BTN_UP        105
#define ID_BTN_THEME     106
#define ID_BTN_REVEAL    107
#define ID_BTN_RECYCLE   108
#define ID_EDIT_FILTER   109
#define ID_LISTVIEW      110
#define ID_STATUSBAR     111
#define ID_PROGRESSBAR   112

#define IDM_CTX_ZOOM     201
#define IDM_CTX_REVEAL   202
#define IDM_CTX_COPY     203
#define IDM_CTX_RECYCLE  204

#define WM_SCAN_PROGRESS (WM_APP + 1)
#define WM_SCAN_DONE     (WM_APP + 2)

#define DS_MAX_ARCS      2048
#define DS_MAX_RECTS     2048
#define DS_SB_STACK_CAP  1024

/* Hardlink dedupe thresholds: 64 KiB globally (4 KiB inside WinSxS) catches
 * hardlinked Windows system DLLs without double-counting 2-5 GB. */
#define DS_HARDLINK_MIN_BYTES        (64ULL * 1024ULL)
#define DS_HARDLINK_WINSXS_MIN_BYTES (4ULL * 1024ULL)

/* ============================================================================
 * Scan Arena & Dynamic Path Builders (Zero Fixed-Depth / Path Limits)
 * ============================================================================ */

typedef struct {
    DsNode *nodes;
    int32_t node_count;
    int32_t node_cap;
    WCHAR *names;
    uint32_t name_len;
    uint32_t name_cap;
    WCHAR *root_path;
    uint64_t cloud_files;
    uint64_t cloud_bytes;
    uint64_t hardlink_saved;
    uint32_t skipped_dirs;
} ScanArena;

static void arena_free(ScanArena *a) {
    if (!a) return;
    ds_free(a->nodes);
    ds_free(a->names);
    ds_free(a->root_path);
    memset(a, 0, sizeof(*a));
}

static int32_t arena_push_node(ScanArena *a, int32_t parent, const WCHAR *name, uint8_t is_dir) {
    if (!a || !name) return -1;
    if (parent >= 0 && parent >= a->node_count) return -1;

    if (a->node_count >= a->node_cap) {
        if (a->node_cap > (INT32_MAX / 2)) return -1;
        int32_t next = a->node_cap ? (a->node_cap * 2) : 8192;
        DsNode *nn = (DsNode *)ds_realloc_array(a->nodes, (size_t)next, sizeof(DsNode));
        if (!nn) return -1;
        a->nodes = nn;
        a->node_cap = next;
    }

    size_t nl = wlen(name);
    if (nl > 65534u) nl = 65534u;
    if (nl + 1u > (size_t)(UINT32_MAX - a->name_len)) return -1;
    uint32_t needed = a->name_len + (uint32_t)nl + 1u;

    if (needed > a->name_cap) {
        uint32_t next = a->name_cap ? a->name_cap : 65536u;
        while (next < needed) {
            if (next > (0x3FFFFFFFu / (uint32_t)sizeof(WCHAR))) {
                next = needed;
                break;
            }
            next *= 2u;
        }
        if (next < needed) return -1;
        WCHAR *nm = (WCHAR *)ds_realloc_array(a->names, (size_t)next, sizeof(WCHAR));
        if (!nm) return -1;
        a->names = nm;
        a->name_cap = next;
    }

    uint32_t off = a->name_len;
    if (nl > 0) memcpy(a->names + off, name, nl * sizeof(WCHAR));
    a->names[off + nl] = 0;
    a->name_len = needed;

    int32_t idx = a->node_count++;
    DsNode *n = &a->nodes[idx];
    memset(n, 0, sizeof(*n));
    n->parent = parent;
    n->first_child = -1;
    n->next_sibling = -1;
    n->name_off = off;
    n->name_len = (uint16_t)nl;
    n->is_dir = is_dir;
    if (parent >= 0) {
        n->next_sibling = a->nodes[parent].first_child;
        a->nodes[parent].first_child = idx;
    }
    return idx;
}

typedef struct {
    WCHAR *buf;
    size_t cap;
    int32_t *chain;
    size_t chain_cap;
} PathBuilder;

static void path_builder_free(PathBuilder *pb) {
    if (!pb) return;
    ds_free(pb->buf);
    ds_free(pb->chain);
    pb->buf = NULL;
    pb->cap = 0;
    pb->chain = NULL;
    pb->chain_cap = 0;
}

static int ensure_wbuf(WCHAR **buf, size_t *cap, size_t needed) {
    if (needed <= *cap && *buf) return 1;
    size_t next = *cap ? *cap : 512;
    while (next < needed) {
        if (next > (((size_t)-1) / 2)) { next = needed; break; }
        next *= 2;
    }
    WCHAR *nb = (WCHAR *)ds_realloc_array(*buf, next, sizeof(WCHAR));
    if (!nb) return 0;
    *buf = nb;
    *cap = next;
    return 1;
}

static int path_builder_build(PathBuilder *pb, const ScanArena *a, int32_t idx) {
    if (!pb || !a || !a->nodes || !a->root_path || idx < 0 || idx >= a->node_count) {
        if (pb && ensure_wbuf(&pb->buf, &pb->cap, 1)) pb->buf[0] = 0;
        return 0;
    }

    size_t depth = 0;
    int32_t cur = idx;
    while (cur > 0 && depth < (size_t)a->node_count) {
        depth++;
        cur = a->nodes[cur].parent;
    }

    if (depth > pb->chain_cap) {
        size_t next_cap = pb->chain_cap ? pb->chain_cap : 64;
        while (next_cap < depth) {
            if (next_cap > (((size_t)-1) / 2)) { next_cap = depth; break; }
            next_cap *= 2;
        }
        int32_t *nc = (int32_t *)ds_realloc_array(pb->chain, next_cap, sizeof(int32_t));
        if (!nc) return 0;
        pb->chain = nc;
        pb->chain_cap = next_cap;
    }

    cur = idx;
    for (size_t i = 0; i < depth; i++) {
        pb->chain[i] = cur;
        cur = a->nodes[cur].parent;
    }

    size_t root_len = wlen(a->root_path);
    size_t total = root_len + 1;
    for (size_t i = 0; i < depth; i++) {
        size_t comp_len = a->nodes[pb->chain[i]].name_len;
        if (total > (((size_t)-1) - comp_len - 2)) return 0;
        total += 1 + comp_len;
    }

    if (!ensure_wbuf(&pb->buf, &pb->cap, total)) return 0;

    size_t pos = 0;
    if (root_len > 0) {
        memcpy(pb->buf, a->root_path, root_len * sizeof(WCHAR));
        pos = root_len;
    }
    for (size_t i = depth; i > 0; i--) {
        int32_t node_i = pb->chain[i - 1];
        if (pos > 0 && pb->buf[pos - 1] != L'\\' && pb->buf[pos - 1] != L'/') {
            pb->buf[pos++] = L'\\';
        }
        uint16_t clen = a->nodes[node_i].name_len;
        if (clen > 0) {
            memcpy(pb->buf + pos, a->names + a->nodes[node_i].name_off, (size_t)clen * sizeof(WCHAR));
            pos += clen;
        }
    }
    pb->buf[pos] = 0;
    return 1;
}

static WCHAR *build_node_path_alloc(const ScanArena *a, int32_t idx) {
    PathBuilder pb = { 0 };
    if (!path_builder_build(&pb, a, idx)) {
        path_builder_free(&pb);
        return NULL;
    }
    ds_free(pb.chain);
    return pb.buf;
}

/* Prepend \\?\ or \\?\UNC\ into dynamically sized heap buffer. */
static int to_extended_path_into(const WCHAR *in, WCHAR **buf, size_t *cap) {
    if (!in) return 0;
    size_t l = wlen(in);
    if (l >= 4 && in[0] == L'\\' && in[1] == L'\\' && in[2] == L'?' && in[3] == L'\\') {
        if (!ensure_wbuf(buf, cap, l + 4)) return 0;
        memcpy(*buf, in, (l + 1) * sizeof(WCHAR));
        return 1;
    }
    if (l >= 2 && in[0] == L'\\' && in[1] == L'\\') {
        if (!ensure_wbuf(buf, cap, l + 10)) return 0;
        memcpy(*buf, L"\\\\?\\UNC\\", 8 * sizeof(WCHAR));
        memcpy(*buf + 8, in + 2, (l - 1) * sizeof(WCHAR));
        return 1;
    }
    if (l >= 2 && in[1] == L':') {
        if (!ensure_wbuf(buf, cap, l + 8)) return 0;
        memcpy(*buf, L"\\\\?\\", 4 * sizeof(WCHAR));
        memcpy(*buf + 4, in, (l + 1) * sizeof(WCHAR));
        return 1;
    }
    if (!ensure_wbuf(buf, cap, l + 4)) return 0;
    memcpy(*buf, in, (l + 1) * sizeof(WCHAR));
    return 1;
}

/* ============================================================================
 * Live Scan Progress Packet & Application State
 * ============================================================================ */

typedef struct {
    int32_t node_idx;
    int32_t branch_idx;
    uint8_t in_winsxs;
} ScanStackItem;

typedef struct {
    uint32_t gen;
    uint32_t total_files;
    uint32_t total_dirs;
    uint64_t total_bytes;
    uint64_t total_alloc;
    uint64_t vol_used_bytes;
    int32_t branch_count;
    DsLiveBranchSnap branches[DS_LIVE_SNAP_MAX];
    WCHAR cur_path[260];
} LiveProgressPacket;

typedef struct {
    HWND hwnd;
    HWND combo_drive;
    HWND btn_browse;
    HWND btn_scan;
    HWND btn_view;
    HWND btn_up;
    HWND btn_theme;
    HWND btn_reveal;
    HWND btn_recycle;
    HWND edit_filter;
    HWND listview;
    HWND statusbar;
    HWND progressbar;

    HFONT ui_font;
    HFONT bold_font;
    HFONT small_font;
    UINT dpi;

    ScanArena arena;
    HANDLE scan_thread;
    uint32_t scan_gen;
    WCHAR *queued_scan_path;
    volatile LONG cancel_flag;
    volatile LONG scan_running;
    volatile LONG live_pkt;             /* Lock-free XP-safe 32-bit pointer handoff */
    LiveProgressPacket *live_view_pkt;  /* UI-owned latest live progress snapshot */
    int live_view_active;               /* 1 while ListView/Chart display live scan progress */
    int progress_mode;                  /* 0 = hidden, 1 = marquee, 2 = determinate */

    int32_t current_dir;
    int32_t hovered_node;
    int32_t selected_node;
    int view_mode;    /* 0 = Sunburst, 1 = Treemap */
    int dark_mode;    /* 1 = Dark, 0 = Light */
    int sort_col;     /* 0=Name, 1=Size, 2=On Disk, 3=Files, 4=Share */
    int sort_asc;     /* 0=Desc, 1=Asc */
    int suppressing_lv_notify;
    WCHAR filter_text[256];

    RECT chart_rect;
    DsArc *arcs;
    int arc_count;
    DsRect *rects;
    int rect_count;
    DsSunburstFrame *sb_scratch;

    DsNode live_nodes[DS_LIVE_SNAP_MAX + 1];
    int32_t live_children[DS_LIVE_SNAP_MAX];

    int32_t *list_nodes;
    int list_count;
    int list_cap;

    int32_t *chart_children;
    int chart_child_count;
    int chart_child_cap;

    double sb_cx, sb_cy, sb_inner_r, sb_ring_w;
} AppState;

static AppState g_app;

/* Forward declarations */
static void start_scan_path(const WCHAR *path);
static void request_scan_path(const WCHAR *path);
static void refresh_layout_and_list(void);
static void recompute_chart_layout(void);

static void drain_live_packets(void) {
    LiveProgressPacket *pending = (LiveProgressPacket *)(uintptr_t)InterlockedExchange(&g_app.live_pkt, 0);
    if (pending) ds_free(pending);
    if (g_app.live_view_pkt) {
        ds_free(g_app.live_view_pkt);
        g_app.live_view_pkt = NULL;
    }
}

static int sc(int px) {
    return MulDiv(px, (int)(g_app.dpi ? g_app.dpi : 96u), 96);
}

static UINT get_window_dpi(HWND hwnd) {
    typedef UINT (WINAPI *GetDpiForWindowFn)(HWND);
    HMODULE u32 = GetModuleHandleW(L"user32.dll");
    if (u32) {
        GetDpiForWindowFn fn = (GetDpiForWindowFn)(void *)GetProcAddress(u32, "GetDpiForWindow");
        if (fn && hwnd) {
            UINT d = fn(hwnd);
            if (d >= 48u && d <= 960u) return d;
        }
    }
    HDC hdc = GetDC(hwnd);
    UINT dpi = 96u;
    if (hdc) {
        int lx = GetDeviceCaps(hdc, LOGPIXELSX);
        if (lx >= 48 && lx <= 960) dpi = (UINT)lx;
        ReleaseDC(hwnd, hdc);
    }
    return dpi;
}

static void recreate_fonts(void) {
    if (g_app.ui_font) { DeleteObject(g_app.ui_font); g_app.ui_font = NULL; }
    if (g_app.bold_font) { DeleteObject(g_app.bold_font); g_app.bold_font = NULL; }
    if (g_app.small_font) { DeleteObject(g_app.small_font); g_app.small_font = NULL; }

    LOGFONTW lf;
    memset(&lf, 0, sizeof(lf));

    NONCLIENTMETRICSW ncm;
    memset(&ncm, 0, sizeof(ncm));
    ncm.cbSize = sizeof(ncm);
    BOOL got_ncm = SystemParametersInfoW(SPI_GETNONCLIENTMETRICS, ncm.cbSize, &ncm, 0);
    if (!got_ncm && sizeof(ncm) > sizeof(int)) {
        /* Windows XP rejects cbSize if SDK struct includes Vista's iPaddedBorderWidth. */
        ncm.cbSize = sizeof(ncm) - sizeof(int);
        got_ncm = SystemParametersInfoW(SPI_GETNONCLIENTMETRICS, ncm.cbSize, &ncm, 0);
    }

    if (got_ncm && ncm.lfMessageFont.lfFaceName[0]) {
        lf = ncm.lfMessageFont;
    } else {
        DWORD ver = GetVersion();
        DWORD major = (DWORD)(LOBYTE(LOWORD(ver)));
        wcopy(lf.lfFaceName, LF_FACESIZE, (major >= 6) ? L"Segoe UI" : L"Tahoma");
        lf.lfCharSet = DEFAULT_CHARSET;
    }

    lf.lfHeight = -MulDiv(9, (int)g_app.dpi, 72);
    lf.lfWidth = 0;
    lf.lfWeight = FW_NORMAL;
    lf.lfQuality = CLEARTYPE_QUALITY;
    g_app.ui_font = CreateFontIndirectW(&lf);

    lf.lfHeight = -MulDiv(10, (int)g_app.dpi, 72);
    lf.lfWeight = FW_SEMIBOLD;
    g_app.bold_font = CreateFontIndirectW(&lf);

    lf.lfHeight = -MulDiv(8, (int)g_app.dpi, 72);
    lf.lfWeight = FW_NORMAL;
    g_app.small_font = CreateFontIndirectW(&lf);
}

static void apply_fonts_to_controls(void) {
    HWND ctrls[] = {
        g_app.combo_drive, g_app.btn_browse, g_app.btn_scan, g_app.btn_view,
        g_app.btn_up, g_app.btn_theme, g_app.btn_reveal, g_app.btn_recycle,
        g_app.edit_filter, g_app.listview, g_app.statusbar
    };
    for (int i = 0; i < (int)(sizeof(ctrls) / sizeof(ctrls[0])); i++) {
        if (ctrls[i]) SendMessageW(ctrls[i], WM_SETFONT, (WPARAM)g_app.ui_font, TRUE);
    }
}

static void apply_listview_column_widths(void) {
    static const int BASE_W[5] = { 196, 78, 78, 62, 54 };
    for (int i = 0; i < 5; i++) {
        ListView_SetColumnWidth(g_app.listview, i, sc(BASE_W[i]));
    }
}

/* Signature milkweed.app green first, interleaved high-contrast sibling palette */
static const COLORREF PALETTE_LIGHT[10] = {
    RGB(0x2d, 0x6a, 0x4f), RGB(0x2b, 0x9e, 0xb3), RGB(0xd9, 0xa4, 0x41),
    RGB(0xd4, 0x6b, 0x48), RGB(0x8f, 0x7a, 0xe6), RGB(0x40, 0x91, 0x6c),
    RGB(0xd9, 0x48, 0x85), RGB(0x5a, 0x7d, 0x9a), RGB(0x52, 0xb7, 0x88),
    RGB(0xa6, 0x8a, 0x64)
};

static COLORREF adjust_rgb(COLORREF c, int delta) {
    int r = (int)GetRValue(c) + delta;
    int g = (int)GetGValue(c) + delta;
    int b = (int)GetBValue(c) + delta;
    if (r < 12) r = 12; if (r > 250) r = 250;
    if (g < 12) g = 12; if (g > 250) g = 250;
    if (b < 12) b = 12; if (b > 250) b = 250;
    return RGB(r, g, b);
}

static COLORREF shade_color(COLORREF c, int depth, int dark, int hovered, int selected) {
    int delta = dark ? (-(depth - 1) * 14) : ((depth - 1) * 16);
    if (hovered) delta += dark ? 30 : -20;
    if (selected) delta += dark ? 18 : -12;
    return adjust_rgb(c, delta);
}

/* ============================================================================
 * Linked-List Size Sort & Iterative Merge Sort for ListView Columns
 * ============================================================================ */

static int32_t sort_children_list(DsNode *nodes, int32_t head) {
    if (head < 0 || nodes[head].next_sibling < 0) return head;
    int32_t slow = head, fast = nodes[head].next_sibling;
    while (fast >= 0 && nodes[fast].next_sibling >= 0) {
        slow = nodes[slow].next_sibling;
        fast = nodes[nodes[fast].next_sibling].next_sibling;
    }
    int32_t right = nodes[slow].next_sibling;
    nodes[slow].next_sibling = -1;
    int32_t a = sort_children_list(nodes, head);
    int32_t b = sort_children_list(nodes, right);

    int32_t res = -1, tail = -1;
    while (a >= 0 && b >= 0) {
        int32_t pick;
        if (nodes[a].size >= nodes[b].size) { pick = a; a = nodes[a].next_sibling; }
        else { pick = b; b = nodes[b].next_sibling; }
        nodes[pick].next_sibling = -1;
        if (res < 0) res = tail = pick;
        else { nodes[tail].next_sibling = pick; tail = pick; }
    }
    int32_t rem = (a >= 0) ? a : b;
    if (res < 0) res = rem;
    else nodes[tail].next_sibling = rem;
    return res;
}

static int compare_list_nodes(int32_t ia, int32_t ib) {
    const DsNode *a = &g_app.arena.nodes[ia];
    const DsNode *b = &g_app.arena.nodes[ib];
    int cmp = 0;

    switch (g_app.sort_col) {
    case 0: /* Name */
        cmp = wicmp(g_app.arena.names + a->name_off, g_app.arena.names + b->name_off);
        break;
    case 2: /* On Disk */
        if (a->allocated != b->allocated) cmp = (a->allocated < b->allocated) ? -1 : 1;
        break;
    case 3: { /* Files */
        uint32_t fa = a->is_dir ? a->file_count : 1u;
        uint32_t fb = b->is_dir ? b->file_count : 1u;
        if (fa != fb) cmp = (fa < fb) ? -1 : 1;
        break;
    }
    case 1: /* Size */
    case 4: /* Share (monotonic with Size) */
    default:
        if (a->size != b->size) cmp = (a->size < b->size) ? -1 : 1;
        break;
    }

    if (cmp == 0) {
        if (a->size != b->size) cmp = (a->size < b->size) ? -1 : 1;
        else cmp = wicmp(g_app.arena.names + a->name_off, g_app.arena.names + b->name_off);
    }
    return g_app.sort_asc ? cmp : -cmp;
}

static void sort_list_nodes_mergesort(int32_t *arr, int n) {
    if (!arr || n <= 1) return;
    int32_t *tmp = (int32_t *)ds_alloc_array((size_t)n, sizeof(int32_t));
    if (!tmp) return;

    for (int width = 1; width < n; width *= 2) {
        for (int left = 0; left < n; left += 2 * width) {
            int mid = left + width;
            if (mid > n) mid = n;
            int right = left + 2 * width;
            if (right > n) right = n;

            int i = left, j = mid, k = left;
            while (i < mid && j < right) {
                if (compare_list_nodes(arr[i], arr[j]) <= 0) tmp[k++] = arr[i++];
                else tmp[k++] = arr[j++];
            }
            while (i < mid) tmp[k++] = arr[i++];
            while (j < right) tmp[k++] = arr[j++];
            memcpy(arr + left, tmp + left, (size_t)(right - left) * sizeof(int32_t));
        }
    }
    ds_free(tmp);
}

static void update_header_sort_indicator(void) {
    HWND hdr = ListView_GetHeader(g_app.listview);
    if (!hdr) return;
    for (int i = 0; i < 5; i++) {
        HDITEMW hdi;
        memset(&hdi, 0, sizeof(hdi));
        hdi.mask = HDI_FORMAT;
        if (Header_GetItem(hdr, i, &hdi)) {
            hdi.fmt &= ~(HDF_SORTUP | HDF_SORTDOWN);
            if (i == g_app.sort_col) {
                hdi.fmt |= g_app.sort_asc ? HDF_SORTUP : HDF_SORTDOWN;
            }
            Header_SetItem(hdr, i, &hdi);
        }
    }
}

/* ============================================================================
 * Background Scanner Thread (XP SP3 – Win11 Safe, OneDrive/WOF Aware, Fast)
 * ============================================================================ */

typedef struct {
    WCHAR *root_path;
    uint32_t gen;
} ScanJob;

typedef HANDLE (WINAPI *FindFirstFileExWFn)(
    LPCWSTR, FINDEX_INFO_LEVELS, LPVOID, FINDEX_SEARCH_OPS, LPVOID, DWORD
);

static void emit_live_progress(
    uint32_t gen,
    const ScanArena *arena,
    const DsLiveBranch *branches,
    int active_branches,
    uint32_t total_files,
    uint32_t total_dirs,
    uint64_t total_bytes,
    uint64_t total_alloc,
    uint64_t vol_used_bytes,
    const WCHAR *cur_path
) {
    LiveProgressPacket *pkt = (LiveProgressPacket *)ds_alloc(sizeof(LiveProgressPacket));
    if (!pkt) return;

    pkt->gen = gen;
    pkt->total_files = total_files;
    pkt->total_dirs = total_dirs;
    pkt->total_bytes = total_bytes;
    pkt->total_alloc = total_alloc;
    pkt->vol_used_bytes = vol_used_bytes;

    if (branches && active_branches > 0) {
        int top_idx[DS_LIVE_SNAP_MAX];
        int n = ds_select_top_live_branches(branches, active_branches, top_idx, DS_LIVE_SNAP_MAX);
        pkt->branch_count = n;
        for (int i = 0; i < n; i++) {
            const DsLiveBranch *src = &branches[top_idx[i]];
            DsLiveBranchSnap *dst = &pkt->branches[i];
            dst->size = src->size;
            dst->allocated = src->allocated;
            dst->files = src->files;
            dst->is_dir = src->is_dir;
            dst->is_overflow = src->is_overflow;
            dst->color_idx = src->color_idx;
            if (!src->is_overflow && src->name_len > 0 && arena->names) {
                uint16_t copy_len = src->name_len;
                if (copy_len >= DS_LIVE_NAME_MAX) copy_len = DS_LIVE_NAME_MAX - 1;
                memcpy(dst->name, arena->names + src->name_off, (size_t)copy_len * sizeof(WCHAR));
                dst->name[copy_len] = 0;
                dst->name_len = copy_len;
            } else {
                dst->name[0] = 0;
                dst->name_len = 0;
            }
        }
    }

    if (cur_path && cur_path[0]) {
        WCHAR clean_path[260];
        if (wlen(cur_path) < 260) {
            ds_strip_extended_prefix_u16((const uint16_t *)cur_path, (uint16_t *)clean_path, 260);
            ds_abbreviate_path_u16((const uint16_t *)clean_path, (uint16_t *)pkt->cur_path, 260);
        } else {
            ds_abbreviate_path_u16((const uint16_t *)cur_path, (uint16_t *)pkt->cur_path, 260);
        }
    }

    LiveProgressPacket *old = (LiveProgressPacket *)(uintptr_t)InterlockedExchange(
        &g_app.live_pkt, (LONG)(uintptr_t)pkt
    );
    if (old) {
        ds_free(old);
    } else if (!PostMessageW(g_app.hwnd, WM_SCAN_PROGRESS, (WPARAM)gen, 0)) {
        LiveProgressPacket *reclaim = (LiveProgressPacket *)(uintptr_t)InterlockedExchange(&g_app.live_pkt, 0);
        if (reclaim) ds_free(reclaim);
    }
}

static DWORD WINAPI scan_worker_proc(LPVOID param) {
    ScanJob *job = (ScanJob *)param;
    uint32_t gen = job ? job->gen : 0u;
    ScanArena *arena = (ScanArena *)ds_alloc(sizeof(ScanArena));
    if (!job || !job->root_path || !arena) {
        if (job) { ds_free(job->root_path); ds_free(job); }
        ds_free(arena);
        InterlockedExchange(&g_app.scan_running, 0);
        PostMessageW(g_app.hwnd, WM_SCAN_DONE, (WPARAM)gen, 0);
        return 0;
    }

    arena->root_path = job->root_path;
    job->root_path = NULL;
    ds_free(job);

    size_t rl = wlen(arena->root_path);
    while (rl > 3 && (arena->root_path[rl - 1] == L'\\' || arena->root_path[rl - 1] == L'/')) {
        arena->root_path[--rl] = 0;
    }
    const WCHAR *root_label = arena->root_path;
    for (size_t i = rl; i > 0; i--) {
        if (arena->root_path[i - 1] == L'\\' && arena->root_path[i]) {
            root_label = &arena->root_path[i];
            break;
        }
    }

    /* Obtain volume used bytes on drive roots (X:\) for determinate progress bar. */
    uint64_t vol_used_bytes = 0;
    {
        uint16_t drv_letter = 0;
        if (ds_is_drive_root_u16((const uint16_t *)arena->root_path, &drv_letter)) {
            WCHAR drv[4] = { (WCHAR)drv_letter, L':', L'\\', 0 };
            ULARGE_INTEGER free_avail, vol_total, vol_free;
            if (GetDiskFreeSpaceExW(drv, &free_avail, &vol_total, &vol_free)) {
                if (vol_total.QuadPart > vol_free.QuadPart) {
                    vol_used_bytes = vol_total.QuadPart - vol_free.QuadPart;
                } else if (vol_total.QuadPart > free_avail.QuadPart) {
                    vol_used_bytes = vol_total.QuadPart - free_avail.QuadPart;
                }
            }
        }
    }

    /* Dynamically probe FindFirstFileExW ONLY on Win7+ (FindExInfoBasic + LARGE_FETCH).
     * Never appears in static ILT; falls back cleanly to FindFirstFileW on XP/Vista. */
    FindFirstFileExWFn pFindFirstFileExW = NULL;
    {
        DWORD ver = GetVersion();
        DWORD maj = (DWORD)(LOBYTE(LOWORD(ver)));
        DWORD min = (DWORD)(HIBYTE(LOWORD(ver)));
        if (maj > 6 || (maj == 6 && min >= 1)) {
            HMODULE k32 = GetModuleHandleW(L"kernel32.dll");
            if (k32) {
                pFindFirstFileExW = (FindFirstFileExWFn)(void *)GetProcAddress(k32, "FindFirstFileExW");
            }
        }
    }

    ScanStackItem *stack = (ScanStackItem *)ds_alloc_array(4096, sizeof(ScanStackItem));
    int32_t stack_cap = 4096, sp = 0;
    DsLiveBranch *branches = (DsLiveBranch *)ds_alloc_array(DS_LIVE_MAX_BRANCHES + 1, sizeof(DsLiveBranch));
    int32_t branch_count = 0;
    int overflow_used = 0;
    if (branches) {
        branches[DS_LIVE_MAX_BRANCHES].is_dir = 1;
        branches[DS_LIVE_MAX_BRANCHES].is_overflow = 1;
        branches[DS_LIVE_MAX_BRANCHES].color_idx = 9;
    }

    PathBuilder pb = { 0 };
    WCHAR *ext_pattern = NULL;
    size_t ext_pattern_cap = 0;
    WCHAR *file_ext = NULL;
    size_t file_ext_cap = 0;
    WCHAR *tmp_ext = NULL;
    size_t tmp_ext_cap = 0;
    DsInodeSet seen_inodes = { 0 };
    int alloc_ok = (stack != NULL && arena_push_node(arena, -1, root_label, 1) == 0);

    uint32_t total_files = 0;
    uint32_t total_dirs = 0;
    uint64_t total_bytes = 0;
    uint64_t total_alloc = 0;

    if (alloc_ok) {
        uint8_t root_winsxs = (uint8_t)ds_path_in_winsxs_u16((const uint16_t *)arena->root_path);
        stack[sp].node_idx = 0;
        stack[sp].branch_idx = -1;
        stack[sp].in_winsxs = root_winsxs;
        sp++;
        DWORD last_tick = GetTickCount();
        uint32_t inner_iter = 0;

        while (sp > 0 && !g_app.cancel_flag) {
            ScanStackItem cur_item = stack[--sp];
            int32_t cur_idx = cur_item.node_idx;
            int32_t cur_branch = cur_item.branch_idx;
            uint64_t hl_min = cur_item.in_winsxs ? DS_HARDLINK_WINSXS_MIN_BYTES : DS_HARDLINK_MIN_BYTES;

            if (!path_builder_build(&pb, arena, cur_idx)) {
                arena->skipped_dirs++;
                continue;
            }
            if (!to_extended_path_into(pb.buf, &ext_pattern, &ext_pattern_cap)) {
                arena->skipped_dirs++;
                continue;
            }
            size_t el = wlen(ext_pattern);
            if (!ensure_wbuf(&ext_pattern, &ext_pattern_cap, el + 4)) {
                arena->skipped_dirs++;
                continue;
            }
            if (el > 0 && ext_pattern[el - 1] != L'\\') ext_pattern[el++] = L'\\';
            ext_pattern[el++] = L'*';
            ext_pattern[el] = 0;

            WIN32_FIND_DATAW fd;
            HANDLE hFind = INVALID_HANDLE_VALUE;
            if (pFindFirstFileExW) {
                /* FindExInfoBasic = 1, FindExSearchNameMatch = 0, FIND_FIRST_EX_LARGE_FETCH = 2 */
                hFind = pFindFirstFileExW(ext_pattern, (FINDEX_INFO_LEVELS)1, &fd, (FINDEX_SEARCH_OPS)0, NULL, 2u);
                if (hFind == INVALID_HANDLE_VALUE && GetLastError() == ERROR_INVALID_PARAMETER) {
                    pFindFirstFileExW = NULL;
                    hFind = FindFirstFileW(ext_pattern, &fd);
                }
            } else {
                hFind = FindFirstFileW(ext_pattern, &fd);
            }

            if (hFind == INVALID_HANDLE_VALUE) {
                arena->skipped_dirs++;
                continue;
            }

            size_t dir_len = wlen(pb.buf);

            do {
                if (g_app.cancel_flag) break;
                if (fd.cFileName[0] == L'.' &&
                    (fd.cFileName[1] == 0 || (fd.cFileName[1] == L'.' && fd.cFileName[2] == 0))) {
                    continue;
                }

                /* Inspect reparse tag: ONLY skip link/mount reparse points; NEVER skip
                 * OneDrive/Cloud placeholders, WOF compression, or NTFS Dedup. */
                if ((fd.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) &&
                    ds_should_skip_reparse_tag(fd.dwReserved0)) {
                    continue;
                }

                if (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) {
                    int32_t cid = arena_push_node(arena, cur_idx, fd.cFileName, 1);
                    if (cid >= 0) {
                        int32_t child_branch = cur_branch;
                        if (cur_branch < 0 && branches) {
                            if (branch_count < DS_LIVE_MAX_BRANCHES) {
                                child_branch = branch_count++;
                                branches[child_branch].name_off = arena->nodes[cid].name_off;
                                branches[child_branch].name_len = arena->nodes[cid].name_len;
                                branches[child_branch].is_dir = 1;
                                branches[child_branch].is_overflow = 0;
                                branches[child_branch].color_idx = (uint8_t)(child_branch % 10);
                            } else {
                                child_branch = DS_LIVE_MAX_BRANCHES;
                                overflow_used = 1;
                            }
                        }

                        uint8_t child_winsxs = cur_item.in_winsxs;
                        if (!child_winsxs &&
                            ds_ieq_u16_ascii((const uint16_t *)fd.cFileName, wlen(fd.cFileName), "winsxs")) {
                            child_winsxs = 1;
                        }

                        if (sp >= stack_cap) {
                            if (stack_cap <= (INT32_MAX / 2)) {
                                int32_t next_cap = stack_cap * 2;
                                ScanStackItem *ns = (ScanStackItem *)ds_realloc_array(
                                    stack, (size_t)next_cap, sizeof(ScanStackItem)
                                );
                                if (ns) {
                                    stack = ns;
                                    stack_cap = next_cap;
                                }
                            }
                        }
                        if (sp < stack_cap) {
                            stack[sp].node_idx = cid;
                            stack[sp].branch_idx = child_branch;
                            stack[sp].in_winsxs = child_winsxs;
                            sp++;
                            total_dirs++;
                        } else {
                            arena->skipped_dirs++;
                        }
                    } else {
                        arena->skipped_dirs++;
                    }
                } else {
                    uint64_t logical = ((uint64_t)fd.nFileSizeHigh << 32) | (uint64_t)fd.nFileSizeLow;
                    uint8_t is_cloud = (fd.dwFileAttributes &
                        (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_OFFLINE)) ? 1 : 0;
                    uint64_t allocated = logical;

                    if (is_cloud) {
                        allocated = 0;
                        arena->cloud_files++;
                        arena->cloud_bytes += logical;
                    } else {
                        int need_comp = (fd.dwFileAttributes & (FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED)) != 0;
                        int need_hardlink = (logical >= hl_min);

                        if (need_comp || need_hardlink) {
                            size_t fn_len = wlen(fd.cFileName);
                            if (ensure_wbuf(&file_ext, &file_ext_cap, dir_len + fn_len + 4)) {
                                memcpy(file_ext, pb.buf, dir_len * sizeof(WCHAR));
                                size_t pos = dir_len;
                                if (pos > 0 && file_ext[pos - 1] != L'\\') file_ext[pos++] = L'\\';
                                memcpy(file_ext + pos, fd.cFileName, (fn_len + 1) * sizeof(WCHAR));

                                if (to_extended_path_into(file_ext, &tmp_ext, &tmp_ext_cap)) {
                                    if (need_comp) {
                                        DWORD hi = 0;
                                        DWORD lo = GetCompressedFileSizeW(tmp_ext, &hi);
                                        if (lo != INVALID_FILE_SIZE || GetLastError() == NO_ERROR) {
                                            allocated = ((uint64_t)hi << 32) | (uint64_t)lo;
                                        }
                                    }
                                    if (need_hardlink) {
                                        HANDLE hf = CreateFileW(
                                            tmp_ext, 0,
                                            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                                            NULL, OPEN_EXISTING,
                                            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                                            NULL
                                        );
                                        if (hf != INVALID_HANDLE_VALUE) {
                                            BY_HANDLE_FILE_INFORMATION bi;
                                            if (GetFileInformationByHandle(hf, &bi) && bi.nNumberOfLinks > 1) {
                                                uint64_t fidx = ((uint64_t)bi.nFileIndexHigh << 32) | (uint64_t)bi.nFileIndexLow;
                                                if (!ds_inodeset_insert(&seen_inodes, bi.dwVolumeSerialNumber, fidx, ds_alloc, ds_free)) {
                                                    arena->hardlink_saved += allocated;
                                                    allocated = 0;
                                                }
                                            }
                                            CloseHandle(hf);
                                        }
                                    }
                                }
                            }
                        }
                    }

                    int32_t cid = arena_push_node(arena, cur_idx, fd.cFileName, 0);
                    if (cid >= 0) {
                        arena->nodes[cid].size = logical;
                        arena->nodes[cid].allocated = allocated;
                        arena->nodes[cid].is_cloud = is_cloud;

                        if (branches) {
                            int32_t b = cur_branch;
                            if (b < 0) {
                                if (branch_count < DS_LIVE_MAX_BRANCHES) {
                                    b = branch_count++;
                                    branches[b].name_off = arena->nodes[cid].name_off;
                                    branches[b].name_len = arena->nodes[cid].name_len;
                                    branches[b].is_dir = 0;
                                    branches[b].is_overflow = 0;
                                    branches[b].color_idx = (uint8_t)(b % 10);
                                } else {
                                    b = DS_LIVE_MAX_BRANCHES;
                                    overflow_used = 1;
                                }
                            }
                            if (b >= 0 && b <= DS_LIVE_MAX_BRANCHES) {
                                branches[b].size += logical;
                                branches[b].allocated += allocated;
                                branches[b].files += 1u;
                            }
                        }
                        total_bytes += logical;
                        total_alloc += allocated;
                        total_files += 1u;
                    }
                }

                /* Periodic check inside huge flat directories (~every 512 entries). */
                if ((++inner_iter & 511u) == 0u) {
                    DWORD now = GetTickCount();
                    if (now - last_tick >= 150u) {
                        last_tick = now;
                        int active_b = overflow_used ? (DS_LIVE_MAX_BRANCHES + 1) : branch_count;
                        emit_live_progress(
                            gen, arena, branches, active_b,
                            total_files, total_dirs, total_bytes, total_alloc, vol_used_bytes, pb.buf
                        );
                    }
                }
            } while (FindNextFileW(hFind, &fd));

            FindClose(hFind);

            DWORD now = GetTickCount();
            if (cur_idx == 0 || (now - last_tick >= 150u)) {
                last_tick = now;
                int active_b = overflow_used ? (DS_LIVE_MAX_BRANCHES + 1) : branch_count;
                emit_live_progress(
                    gen, arena, branches, active_b,
                    total_files, total_dirs, total_bytes, total_alloc, vol_used_bytes, pb.buf
                );
            }
        }
    }

    if (alloc_ok && !g_app.cancel_flag) {
        for (int32_t i = arena->node_count - 1; i > 0; i--) {
            int32_t p = arena->nodes[i].parent;
            if (p >= 0) {
                arena->nodes[p].size += arena->nodes[i].size;
                arena->nodes[p].allocated += arena->nodes[i].allocated;
                if (arena->nodes[i].is_dir) {
                    arena->nodes[p].file_count += arena->nodes[i].file_count;
                    arena->nodes[p].dir_count += arena->nodes[i].dir_count + 1u;
                } else {
                    arena->nodes[p].file_count += 1u;
                }
            }
        }
        for (int32_t i = 0; i < arena->node_count; i++) {
            if (arena->nodes[i].is_dir && arena->nodes[i].first_child >= 0) {
                arena->nodes[i].first_child = sort_children_list(arena->nodes, arena->nodes[i].first_child);
            }
        }
    } else {
        arena_free(arena);
        ds_free(arena);
        arena = NULL;
    }

    ds_inodeset_free(&seen_inodes, ds_free);
    ds_free(tmp_ext);
    ds_free(file_ext);
    ds_free(ext_pattern);
    path_builder_free(&pb);
    ds_free(branches);
    ds_free(stack);

    InterlockedExchange(&g_app.scan_running, 0);
    if (!PostMessageW(g_app.hwnd, WM_SCAN_DONE, (WPARAM)gen, (LPARAM)arena)) {
        if (arena) {
            arena_free(arena);
            ds_free(arena);
        }
    }
    return 0;
}

/* ============================================================================
 * Drives, Status Bar & UI State Helpers
 * ============================================================================ */

static void populate_drives(HWND combo) {
    SendMessageW(combo, CB_RESETCONTENT, 0, 0);
    WCHAR drives[512];
    DWORD len = GetLogicalDriveStringsW(511, drives);
    if (len == 0 || len > 511) return;
    WCHAR *target = (WCHAR *)ds_alloc_array(512, sizeof(WCHAR));
    WCHAR *p = drives;
    while (*p) {
        UINT dt = GetDriveTypeW(p);
        if (dt == DRIVE_FIXED || dt == DRIVE_REMOVABLE || dt == DRIVE_REMOTE) {
            int is_subst = 0;
            if (target) {
                WCHAR dev[3] = { p[0], L':', 0 };
                DWORD tl = QueryDosDeviceW(dev, target, 511);
                is_subst = (tl >= 4 && target[0] == L'\\' && target[1] == L'?' && target[2] == L'?' && target[3] == L'\\');
            }
            if (!is_subst) {
                SendMessageW(combo, CB_ADDSTRING, 0, (LPARAM)p);
            }
        }
        p += wlen(p) + 1;
    }
    ds_free(target);
    SendMessageW(combo, CB_SETCURSEL, 0, 0);
}

static void update_status_text(const WCHAR *msg) {
    if (g_app.statusbar && msg) {
        SendMessageW(g_app.statusbar, SB_SETTEXTW, 0, (LPARAM)msg);
    }
}

static void update_status_for_node(int32_t nid, int include_summary_stats) {
    if (g_app.arena.node_count <= 0 || nid < 0 || nid >= g_app.arena.node_count) return;
    const DsNode *n = &g_app.arena.nodes[nid];
    WCHAR *path = build_node_path_alloc(&g_app.arena, nid);
    if (!path) return;

    WCHAR sbuf[32], abuf[32], fbuf[24], suffix[320];
    format_bytes_w(n->size, sbuf, 32);
    format_bytes_w(n->allocated, abuf, 32);
    format_u32_w(n->is_dir ? n->file_count : 1u, fbuf, 24);

    if (n->is_dir) {
        wsprintfW(suffix, L"  |  %s (%s on disk)  |  %s files", sbuf, abuf, fbuf);
    } else {
        wsprintfW(suffix, L"  |  %s (%s on disk)%s", sbuf, abuf, n->is_cloud ? L"  |  Cloud-only" : L"");
    }

    WCHAR extra[256];
    extra[0] = 0;
    if (include_summary_stats) {
        if (g_app.arena.cloud_files > 0) {
            WCHAR cbuf[32], cfbuf[24];
            format_bytes_w(g_app.arena.cloud_bytes, cbuf, 32);
            format_u32_w((uint32_t)(g_app.arena.cloud_files > 0xFFFFFFFFULL ? 0xFFFFFFFFu : g_app.arena.cloud_files), cfbuf, 24);
            WCHAR part[96];
            wsprintfW(part, L"  |  %s cloud-only (%s)", cfbuf, cbuf);
            wcat(extra, 256, part);
        }
        if (g_app.arena.skipped_dirs > 0) {
            WCHAR skbuf[24], part[64];
            format_u32_w(g_app.arena.skipped_dirs, skbuf, 24);
            wsprintfW(part, L"  |  %s skipped", skbuf);
            wcat(extra, 256, part);
        }
        if (g_app.filter_text[0]) {
            WCHAR shbuf[24], part[64];
            format_u32_w((uint32_t)g_app.list_count, shbuf, 24);
            wsprintfW(part, L"  |  %s shown", shbuf);
            wcat(extra, 256, part);
        }
    }

    size_t total = wlen(path) + wlen(suffix) + wlen(extra) + 2;
    WCHAR *status = (WCHAR *)ds_alloc_array(total, sizeof(WCHAR));
    if (status) {
        wcopy(status, total, path);
        wcat(status, total, suffix);
        wcat(status, total, extra);
        update_status_text(status);
        ds_free(status);
    }
    ds_free(path);
}

static void layout_progress_bar(int client_w) {
    if (!g_app.statusbar || !g_app.progressbar) return;
    if (!g_app.scan_running && g_app.progress_mode == 0) {
        int parts[1] = { -1 };
        SendMessageW(g_app.statusbar, SB_SETPARTS, 1, (LPARAM)parts);
        ShowWindow(g_app.progressbar, SW_HIDE);
        return;
    }

    int pb_pane_w = sc(196);
    if (pb_pane_w > client_w / 3) pb_pane_w = client_w / 3;
    if (pb_pane_w < sc(80)) pb_pane_w = sc(80);
    int split = client_w - pb_pane_w;
    if (split < sc(120)) split = sc(120);

    int parts[2] = { split, -1 };
    SendMessageW(g_app.statusbar, SB_SETPARTS, 2, (LPARAM)parts);

    RECT pr;
    memset(&pr, 0, sizeof(pr));
    if (SendMessageW(g_app.statusbar, SB_GETRECT, 1, (LPARAM)&pr)) {
        int grip = sc(18);
        int x = pr.left + sc(3);
        int y = pr.top + sc(3);
        int pw = (pr.right - pr.left) - sc(6) - grip;
        int ph = (pr.bottom - pr.top) - sc(6);
        if (pw < sc(24)) pw = (pr.right - pr.left) - sc(6);
        if (pw > 0 && ph > 0) {
            MoveWindow(g_app.progressbar, x, y, pw, ph, TRUE);
        }
    }
    ShowWindow(g_app.progressbar, SW_SHOW);
}

static void set_progress_bar_hidden(void) {
    if (!g_app.progressbar) return;
    if (g_app.progress_mode == 1) {
        SendMessageW(g_app.progressbar, PBM_SETMARQUEE, FALSE, 0);
    }
    g_app.progress_mode = 0;
    RECT cr;
    GetClientRect(g_app.hwnd, &cr);
    layout_progress_bar(cr.right - cr.left);
}

static void set_progress_bar_state(uint64_t total_alloc, uint64_t vol_used_bytes) {
    if (!g_app.progressbar) return;
    int need_layout = (g_app.progress_mode == 0);
    if (vol_used_bytes > 0) {
        if (g_app.progress_mode != 2) {
            if (g_app.progress_mode == 1) {
                SendMessageW(g_app.progressbar, PBM_SETMARQUEE, FALSE, 0);
            }
            LONG style = GetWindowLongW(g_app.progressbar, GWL_STYLE);
            if (style & PBS_MARQUEE) {
                SetWindowLongW(g_app.progressbar, GWL_STYLE, style & ~PBS_MARQUEE);
                InvalidateRect(g_app.progressbar, NULL, TRUE);
            }
            SendMessageW(g_app.progressbar, PBM_SETRANGE32, 0, 1000);
            g_app.progress_mode = 2;
        }
        uint32_t pos = ds_calc_progress_permille(total_alloc, vol_used_bytes);
        SendMessageW(g_app.progressbar, PBM_SETPOS, (WPARAM)pos, 0);
    } else {
        if (g_app.progress_mode != 1) {
            LONG style = GetWindowLongW(g_app.progressbar, GWL_STYLE);
            if (!(style & PBS_MARQUEE)) {
                SetWindowLongW(g_app.progressbar, GWL_STYLE, style | PBS_MARQUEE);
                InvalidateRect(g_app.progressbar, NULL, TRUE);
            }
            SendMessageW(g_app.progressbar, PBM_SETMARQUEE, TRUE, 35);
            g_app.progress_mode = 1;
        }
    }
    if (need_layout) {
        RECT cr;
        GetClientRect(g_app.hwnd, &cr);
        layout_progress_bar(cr.right - cr.left);
    }
}

static void recompute_chart_layout(void) {
    g_app.arc_count = 0;
    g_app.rect_count = 0;

    int cw = g_app.chart_rect.right - g_app.chart_rect.left;
    int ch = g_app.chart_rect.bottom - g_app.chart_rect.top;
    if (cw <= 8 || ch <= 8) {
        InvalidateRect(g_app.hwnd, &g_app.chart_rect, FALSE);
        return;
    }

    if (g_app.live_view_active) {
        const LiveProgressPacket *pkt = g_app.live_view_pkt;
        if (!pkt || pkt->branch_count <= 0 || pkt->total_bytes == 0) {
            InvalidateRect(g_app.hwnd, &g_app.chart_rect, FALSE);
            return;
        }
        int ln = ds_build_live_nodes(
            pkt->branches, pkt->branch_count, pkt->total_bytes,
            g_app.live_nodes, g_app.live_children
        );
        if (ln > 0) {
            if (g_app.view_mode == 0) {
                g_app.arc_count = ds_layout_sunburst_with_scratch(
                    g_app.live_nodes, 0, 1, 0.018,
                    g_app.arcs, DS_MAX_ARCS, g_app.sb_scratch, DS_SB_STACK_CAP
                );
                int side = (cw < ch ? cw : ch) - sc(24);
                if (side < sc(80)) side = sc(80);
                g_app.sb_cx = g_app.chart_rect.left + cw * 0.5;
                g_app.sb_cy = g_app.chart_rect.top + ch * 0.5;
                g_app.sb_inner_r = side * 0.18;
                g_app.sb_ring_w = side * 0.48 - g_app.sb_inner_r;
            } else {
                int pad = sc(8);
                g_app.rect_count = ds_layout_treemap(
                    g_app.live_nodes, g_app.live_children, ln,
                    g_app.chart_rect.left + pad, g_app.chart_rect.top + pad,
                    cw - pad * 2, ch - pad * 2, g_app.rects, DS_MAX_RECTS
                );
            }
        }
        InvalidateRect(g_app.hwnd, &g_app.chart_rect, FALSE);
        return;
    }

    if (g_app.arena.node_count <= 0 || g_app.current_dir < 0 || g_app.current_dir >= g_app.arena.node_count) {
        InvalidateRect(g_app.hwnd, &g_app.chart_rect, FALSE);
        return;
    }

    if (g_app.view_mode == 0) {
        g_app.arc_count = ds_layout_sunburst_with_scratch(
            g_app.arena.nodes, g_app.current_dir, 4, 0.018,
            g_app.arcs, DS_MAX_ARCS, g_app.sb_scratch, DS_SB_STACK_CAP
        );
        int side = (cw < ch ? cw : ch) - sc(24);
        if (side < sc(80)) side = sc(80);
        g_app.sb_cx = g_app.chart_rect.left + cw * 0.5;
        g_app.sb_cy = g_app.chart_rect.top + ch * 0.5;
        g_app.sb_inner_r = side * 0.14;
        g_app.sb_ring_w = (side * 0.48 - g_app.sb_inner_r) / 4.0;
    } else {
        int pad = sc(8);
        g_app.rect_count = ds_layout_treemap(
            g_app.arena.nodes, g_app.chart_children, g_app.chart_child_count,
            g_app.chart_rect.left + pad, g_app.chart_rect.top + pad,
            cw - pad * 2, ch - pad * 2, g_app.rects, DS_MAX_RECTS
        );
    }

    InvalidateRect(g_app.hwnd, &g_app.chart_rect, FALSE);
}

static void refresh_layout_and_list(void) {
    g_app.list_count = 0;
    g_app.chart_child_count = 0;
    g_app.suppressing_lv_notify = 1;

    int prev_sel = ListView_GetNextItem(g_app.listview, -1, LVNI_SELECTED);
    if (prev_sel >= 0) {
        ListView_SetItemState(g_app.listview, prev_sel, 0, LVIS_SELECTED | LVIS_FOCUSED);
    }

    if (g_app.arena.node_count <= 0 || g_app.current_dir < 0 || g_app.current_dir >= g_app.arena.node_count) {
        ListView_SetItemCountEx(g_app.listview, 0, 0);
        InvalidateRect(g_app.listview, NULL, TRUE);
        g_app.suppressing_lv_notify = 0;
        recompute_chart_layout();
        return;
    }

    const DsNode *root = &g_app.arena.nodes[g_app.current_dir];
    int has_filter = (g_app.filter_text[0] != 0);

    /* Dynamically collect ALL matching non-deleted children (O(1) virtual ListView display). */
    for (int32_t cid = root->first_child; cid >= 0; cid = g_app.arena.nodes[cid].next_sibling) {
        const DsNode *cn = &g_app.arena.nodes[cid];
        if (cn->deleted) continue;
        if (has_filter && !wicontains(g_app.arena.names + cn->name_off, g_app.filter_text)) {
            continue;
        }
        if (g_app.list_count >= g_app.list_cap) {
            int next_cap = g_app.list_cap ? g_app.list_cap * 2 : 512;
            int32_t *nl = (int32_t *)ds_realloc_array(g_app.list_nodes, (size_t)next_cap, sizeof(int32_t));
            if (!nl) break;
            g_app.list_nodes = nl;
            g_app.list_cap = next_cap;
        }
        g_app.list_nodes[g_app.list_count++] = cid;
    }

    /* Preserve descending-by-size order for squarified Treemap layout. */
    if (g_app.list_count > g_app.chart_child_cap) {
        int next_cap = g_app.list_count;
        int32_t *nc = (int32_t *)ds_realloc_array(g_app.chart_children, (size_t)next_cap, sizeof(int32_t));
        if (nc) {
            g_app.chart_children = nc;
            g_app.chart_child_cap = next_cap;
        }
    }
    if (g_app.chart_children && g_app.list_count <= g_app.chart_child_cap && g_app.list_count > 0) {
        memcpy(g_app.chart_children, g_app.list_nodes, (size_t)g_app.list_count * sizeof(int32_t));
        g_app.chart_child_count = g_app.list_count;
    }

    /* Apply user column sort to ListView (skip if already sorted by Size descending). */
    if (!(g_app.sort_col == 1 && !g_app.sort_asc)) {
        sort_list_nodes_mergesort(g_app.list_nodes, g_app.list_count);
    }
    update_header_sort_indicator();

    ListView_SetItemCountEx(g_app.listview, g_app.list_count, 0);
    if (g_app.list_count > 0) {
        ListView_EnsureVisible(g_app.listview, 0, FALSE);
    }
    InvalidateRect(g_app.listview, NULL, TRUE);
    g_app.suppressing_lv_notify = 0;

    recompute_chart_layout();
    update_status_for_node(g_app.current_dir, 1);
}

static void select_node_in_list(int32_t target_nid) {
    if (target_nid < 0 || target_nid >= g_app.arena.node_count || g_app.list_count <= 0) return;

    /* Find direct match or walk up to direct child of current_dir (for outer Sunburst rings). */
    int32_t match_nid = target_nid;
    int guard = 0;
    while (match_nid > 0 && g_app.arena.nodes[match_nid].parent != g_app.current_dir && guard < g_app.arena.node_count) {
        match_nid = g_app.arena.nodes[match_nid].parent;
        guard++;
    }

    int found = -1;
    for (int i = 0; i < g_app.list_count; i++) {
        if (g_app.list_nodes[i] == target_nid) { found = i; break; }
    }
    if (found < 0 && match_nid != target_nid) {
        for (int i = 0; i < g_app.list_count; i++) {
            if (g_app.list_nodes[i] == match_nid) { found = i; break; }
        }
    }
    if (found < 0) return;

    g_app.suppressing_lv_notify = 1;
    int prev = ListView_GetNextItem(g_app.listview, -1, LVNI_SELECTED);
    if (prev >= 0 && prev != found) {
        ListView_SetItemState(g_app.listview, prev, 0, LVIS_SELECTED | LVIS_FOCUSED);
    }
    ListView_SetItemState(g_app.listview, found, LVIS_SELECTED | LVIS_FOCUSED, LVIS_SELECTED | LVIS_FOCUSED);
    ListView_EnsureVisible(g_app.listview, found, FALSE);
    g_app.suppressing_lv_notify = 0;
}

/* ============================================================================
 * Zero-Flicker Double-Buffered GDI Sunburst & Cushion Treemap Renderers
 * ============================================================================ */

static void draw_empty_state(HDC hdc, int w, int h, COLORREF muted, const WCHAR *msg) {
    RECT full = { 0, 0, w, h };
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, muted);
    SelectObject(hdc, g_app.ui_font);
    DrawTextW(hdc, msg, -1, &full, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

static void draw_sunburst_gdi(HDC hdc, int ox, int oy, int w, int h) {
    COLORREF bg = g_app.dark_mode ? RGB(0x11, 0x15, 0x19) : RGB(0xf7, 0xf8, 0xfa);
    COLORREF border = g_app.dark_mode ? RGB(0x1b, 0x22, 0x29) : RGB(0xff, 0xff, 0xff);
    COLORREF hub_bg = g_app.dark_mode ? RGB(0x18, 0x1e, 0x24) : RGB(0xff, 0xff, 0xff);
    COLORREF accent = g_app.dark_mode ? RGB(0x74, 0xc6, 0x9d) : RGB(0x2d, 0x6a, 0x4f);
    COLORREF ink = g_app.dark_mode ? RGB(0xec, 0xf2, 0xf8) : RGB(0x14, 0x19, 0x1f);
    COLORREF muted = g_app.dark_mode ? RGB(0x91, 0x9c, 0xa8) : RGB(0x57, 0x60, 0x6a);

    RECT full = { 0, 0, w, h };
    HBRUSH b_bg = CreateSolidBrush(bg);
    FillRect(hdc, &full, b_bg);
    DeleteObject(b_bg);

    if (g_app.live_view_active) {
        if (!g_app.live_view_pkt || g_app.arc_count == 0) {
            draw_empty_state(hdc, w, h, muted, L"Scanning...");
            return;
        }
    } else {
        if (g_app.arena.node_count <= 0) {
            draw_empty_state(hdc, w, h, muted, L"Select a drive or folder and click Scan.");
            return;
        }
        if (g_app.arc_count == 0) {
            draw_empty_state(hdc, w, h, muted, L"Empty folder.");
            return;
        }
    }

    double cx = g_app.sb_cx - ox;
    double cy = g_app.sb_cy - oy;
    HPEN pen = CreatePen(PS_SOLID, 1, border);
    HPEN sel_pen = CreatePen(PS_SOLID, 2, accent);
    HPEN old_pen = (HPEN)SelectObject(hdc, pen);

    POINT pts[132];
    for (int i = 0; i < g_app.arc_count; i++) {
        const DsArc *a = &g_app.arcs[i];
        double r0 = g_app.sb_inner_r + (a->depth - 1) * g_app.sb_ring_w + 1.0;
        double r1 = g_app.sb_inner_r + a->depth * g_app.sb_ring_w - 1.0;
        double span = a->end_angle - a->start_angle;
        int steps = (int)(span * 18.0);
        if (steps < 3) steps = 3;
        if (steps > 60) steps = 60;

        int pn = 0;
        for (int s = 0; s <= steps; s++) {
            double ang = a->start_angle + span * ((double)s / (double)steps) - DS_PI * 0.5;
            pts[pn].x = (LONG)(cx + r1 * ds_cos(ang));
            pts[pn].y = (LONG)(cy + r1 * ds_sin(ang));
            pn++;
        }
        for (int s = steps; s >= 0; s--) {
            double ang = a->start_angle + span * ((double)s / (double)steps) - DS_PI * 0.5;
            pts[pn].x = (LONG)(cx + r0 * ds_cos(ang));
            pts[pn].y = (LONG)(cy + r0 * ds_sin(ang));
            pn++;
        }

        int is_hov = (!g_app.live_view_active && a->node_idx == g_app.hovered_node);
        int is_sel = (!g_app.live_view_active && a->node_idx == g_app.selected_node);
        uint8_t cidx = a->branch_idx;
        if (g_app.live_view_active && g_app.live_view_pkt &&
            a->node_idx >= 1 && a->node_idx <= g_app.live_view_pkt->branch_count) {
            cidx = g_app.live_view_pkt->branches[a->node_idx - 1].color_idx;
        }
        COLORREF base = PALETTE_LIGHT[cidx % 10];
        COLORREF fill = shade_color(base, a->depth, g_app.dark_mode, is_hov, is_sel);

        SelectObject(hdc, is_sel ? sel_pen : pen);
        HBRUSH br = CreateSolidBrush(fill);
        HBRUSH old_br = (HBRUSH)SelectObject(hdc, br);
        Polygon(hdc, pts, pn);
        SelectObject(hdc, old_br);
        DeleteObject(br);
    }

    int ir = (int)g_app.sb_inner_r - 1;
    HPEN hub_pen = CreatePen(PS_SOLID, 2, accent);
    SelectObject(hdc, hub_pen);
    HBRUSH hub_br = CreateSolidBrush(hub_bg);
    HBRUSH old_br = (HBRUSH)SelectObject(hdc, hub_br);
    Ellipse(hdc, (int)cx - ir, (int)cy - ir, (int)cx + ir, (int)cy + ir);
    SelectObject(hdc, old_br);
    DeleteObject(hub_br);
    SelectObject(hdc, old_pen);
    DeleteObject(pen);
    DeleteObject(sel_pen);
    DeleteObject(hub_pen);

    WCHAR sz[32];
    WCHAR sub_buf[48];
    const WCHAR *sub_label = NULL;
    if (g_app.live_view_active && g_app.live_view_pkt) {
        const LiveProgressPacket *pkt = g_app.live_view_pkt;
        format_bytes_w(pkt->total_bytes, sz, 32);
        if (pkt->vol_used_bytes > 0) {
            uint32_t pct = ds_calc_progress_permille(pkt->total_alloc, pkt->vol_used_bytes) / 10u;
            wsprintfW(sub_buf, L"Scanning %u%%", pct);
            sub_label = sub_buf;
        } else {
            sub_label = L"Scanning...";
        }
    } else {
        int32_t show_idx = (g_app.hovered_node >= 0 && g_app.hovered_node < g_app.arena.node_count)
            ? g_app.hovered_node
            : ((g_app.selected_node >= 0 && g_app.selected_node < g_app.arena.node_count)
                ? g_app.selected_node
                : g_app.current_dir);
        const DsNode *sn = &g_app.arena.nodes[show_idx];
        format_bytes_w(sn->size, sz, 32);
        sub_label = g_app.arena.names + sn->name_off;
    }

    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, ink);
    SelectObject(hdc, g_app.bold_font);
    RECT tr1 = { (LONG)(cx - ir + sc(6)), (LONG)(cy - sc(18)), (LONG)(cx + ir - sc(6)), (LONG)(cy + sc(2)) };
    DrawTextW(hdc, sz, -1, &tr1, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

    SetTextColor(hdc, muted);
    SelectObject(hdc, g_app.ui_font);
    RECT tr2 = { (LONG)(cx - ir + sc(8)), (LONG)(cy + sc(2)), (LONG)(cx + ir - sc(8)), (LONG)(cy + sc(22)) };
    DrawTextW(hdc, sub_label, -1, &tr2, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
}

static void draw_treemap_gdi(HDC hdc, int ox, int oy, int w, int h) {
    COLORREF bg = g_app.dark_mode ? RGB(0x11, 0x15, 0x19) : RGB(0xf7, 0xf8, 0xfa);
    COLORREF border = g_app.dark_mode ? RGB(0x1b, 0x22, 0x29) : RGB(0xff, 0xff, 0xff);
    COLORREF accent = g_app.dark_mode ? RGB(0x74, 0xc6, 0x9d) : RGB(0x2d, 0x6a, 0x4f);
    COLORREF muted = g_app.dark_mode ? RGB(0x91, 0x9c, 0xa8) : RGB(0x57, 0x60, 0x6a);

    RECT full = { 0, 0, w, h };
    HBRUSH b_bg = CreateSolidBrush(bg);
    FillRect(hdc, &full, b_bg);
    DeleteObject(b_bg);

    if (g_app.live_view_active) {
        if (!g_app.live_view_pkt || g_app.rect_count == 0) {
            draw_empty_state(hdc, w, h, muted, L"Scanning...");
            return;
        }
    } else {
        if (g_app.arena.node_count <= 0) {
            draw_empty_state(hdc, w, h, muted, L"Select a drive or folder and click Scan.");
            return;
        }
        if (g_app.rect_count == 0) {
            draw_empty_state(hdc, w, h, muted, g_app.filter_text[0] ? L"No matching items." : L"Empty folder.");
            return;
        }
    }

    HPEN pen = CreatePen(PS_SOLID, 1, border);
    HPEN sel_pen = CreatePen(PS_SOLID, 2, accent);
    HPEN old_pen = (HPEN)SelectObject(hdc, pen);
    SetBkMode(hdc, TRANSPARENT);

    for (int i = 0; i < g_app.rect_count; i++) {
        const DsRect *r = &g_app.rects[i];
        int rx = r->x - ox;
        int ry = r->y - oy;
        int rw = r->w;
        int rh = r->h;

        int is_hov = (!g_app.live_view_active && r->node_idx == g_app.hovered_node);
        int is_sel = (!g_app.live_view_active && r->node_idx == g_app.selected_node);
        uint8_t cidx = r->branch_idx;
        if (g_app.live_view_active && g_app.live_view_pkt &&
            r->node_idx >= 1 && r->node_idx <= g_app.live_view_pkt->branch_count) {
            cidx = g_app.live_view_pkt->branches[r->node_idx - 1].color_idx;
        }
        COLORREF fill = shade_color(PALETTE_LIGHT[cidx % 10], 1, g_app.dark_mode, is_hov, is_sel);

        HBRUSH br = CreateSolidBrush(fill);
        HBRUSH old_br = (HBRUSH)SelectObject(hdc, br);
        SelectObject(hdc, pen);
        Rectangle(hdc, rx, ry, rx + rw, ry + rh);
        SelectObject(hdc, old_br);
        DeleteObject(br);

        /* Cushion highlight / shadow bevels */
        if (rw >= 4 && rh >= 4) {
            HPEN p_hi = CreatePen(PS_SOLID, 1, adjust_rgb(fill, 38));
            HPEN p_lo = CreatePen(PS_SOLID, 1, adjust_rgb(fill, -42));
            SelectObject(hdc, p_hi);
            MoveToEx(hdc, rx + 1, ry + rh - 2, NULL);
            LineTo(hdc, rx + 1, ry + 1);
            LineTo(hdc, rx + rw - 1, ry + 1);
            SelectObject(hdc, p_lo);
            MoveToEx(hdc, rx + rw - 2, ry + 2, NULL);
            LineTo(hdc, rx + rw - 2, ry + rh - 2);
            LineTo(hdc, rx + 1, ry + rh - 2);
            SelectObject(hdc, pen);
            DeleteObject(p_hi);
            DeleteObject(p_lo);
        }
        if (rw >= 10 && rh >= 10) {
            HPEN p_hi2 = CreatePen(PS_SOLID, 1, adjust_rgb(fill, 18));
            HPEN p_lo2 = CreatePen(PS_SOLID, 1, adjust_rgb(fill, -20));
            SelectObject(hdc, p_hi2);
            MoveToEx(hdc, rx + 2, ry + rh - 3, NULL);
            LineTo(hdc, rx + 2, ry + 2);
            LineTo(hdc, rx + rw - 2, ry + 2);
            SelectObject(hdc, p_lo2);
            MoveToEx(hdc, rx + rw - 3, ry + 3, NULL);
            LineTo(hdc, rx + rw - 3, ry + rh - 3);
            LineTo(hdc, rx + 2, ry + rh - 3);
            SelectObject(hdc, pen);
            DeleteObject(p_hi2);
            DeleteObject(p_lo2);
        }
        if (is_sel && rw >= 4 && rh >= 4) {
            HBRUSH null_br = (HBRUSH)GetStockObject(NULL_BRUSH);
            HBRUSH obr = (HBRUSH)SelectObject(hdc, null_br);
            SelectObject(hdc, sel_pen);
            Rectangle(hdc, rx + 1, ry + 1, rx + rw - 1, ry + rh - 1);
            SelectObject(hdc, obr);
            SelectObject(hdc, pen);
        }

        /* Crisp name + size text labels on sufficiently large rectangles */
        if (rw >= sc(56) && rh >= sc(20)) {
            const WCHAR *name = L"";
            uint64_t item_size = 0;
            uint8_t item_is_dir = 0;
            if (g_app.live_view_active && g_app.live_view_pkt) {
                int bidx = r->node_idx - 1;
                if (bidx < 0 || bidx >= g_app.live_view_pkt->branch_count) continue;
                const DsLiveBranchSnap *b = &g_app.live_view_pkt->branches[bidx];
                name = b->is_overflow ? L"(Other items)" : (const WCHAR *)b->name;
                item_size = b->size;
                item_is_dir = b->is_dir;
            } else {
                const DsNode *cn = &g_app.arena.nodes[r->node_idx];
                name = g_app.arena.names + cn->name_off;
                item_size = cn->size;
                item_is_dir = cn->is_dir;
            }

            int pad_x = sc(5), pad_y = sc(4);
            int line_h = sc(16);

            SelectObject(hdc, item_is_dir ? g_app.bold_font : g_app.ui_font);
            RECT sr = { rx + pad_x + 1, ry + pad_y + 1, rx + rw - pad_x + 1, ry + pad_y + line_h + 1 };
            RECT lr = { rx + pad_x, ry + pad_y, rx + rw - pad_x, ry + pad_y + line_h };
            SetTextColor(hdc, RGB(0x10, 0x14, 0x18));
            DrawTextW(hdc, name, -1, &sr, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            SetTextColor(hdc, RGB(0xff, 0xff, 0xff));
            DrawTextW(hdc, name, -1, &lr, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);

            if (rw >= sc(64) && rh >= sc(36)) {
                WCHAR sz[32];
                format_bytes_w(item_size, sz, 32);
                SelectObject(hdc, g_app.small_font);
                RECT s2 = { rx + pad_x + 1, ry + pad_y + line_h + 1, rx + rw - pad_x + 1, ry + rh - pad_y + 1 };
                RECT l2 = { rx + pad_x, ry + pad_y + line_h, rx + rw - pad_x, ry + rh - pad_y };
                SetTextColor(hdc, RGB(0x10, 0x14, 0x18));
                DrawTextW(hdc, sz, -1, &s2, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
                SetTextColor(hdc, RGB(0xe6, 0xed, 0xf3));
                DrawTextW(hdc, sz, -1, &l2, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            }
        }
    }

    SelectObject(hdc, old_pen);
    DeleteObject(pen);
    DeleteObject(sel_pen);
}

/* ============================================================================
 * Theme, Layout & User Actions
 * ============================================================================ */

static void apply_dwm_dark_titlebar(HWND hwnd, BOOL dark) {
    /* Optional dynamic lookup so Windows XP (which has no dwmapi.dll) loads cleanly. */
    HMODULE dwm = LoadLibraryW(L"dwmapi.dll");
    if (!dwm) return;
    typedef HRESULT (WINAPI *DwmSetAttrFn)(HWND, DWORD, LPCVOID, DWORD);
    DwmSetAttrFn fn = (DwmSetAttrFn)(void *)GetProcAddress(dwm, "DwmSetWindowAttribute");
    if (fn) {
        /* Try attr 20 (Win10 20H1 / Win11), fall back to attr 19 (Win10 1809-1909). */
        if (FAILED(fn(hwnd, 20u, &dark, sizeof(dark)))) {
            fn(hwnd, 19u, &dark, sizeof(dark));
        }
    }
    FreeLibrary(dwm);
}

static void apply_theme_to_controls(void) {
    COLORREF bg = g_app.dark_mode ? RGB(0x16, 0x1b, 0x22) : RGB(0xff, 0xff, 0xff);
    COLORREF fg = g_app.dark_mode ? RGB(0xe6, 0xed, 0xf3) : RGB(0x14, 0x19, 0x1f);
    ListView_SetBkColor(g_app.listview, bg);
    ListView_SetTextBkColor(g_app.listview, bg);
    ListView_SetTextColor(g_app.listview, fg);
    SetWindowTextW(g_app.btn_theme, g_app.dark_mode ? L"Light" : L"Dark");
    apply_dwm_dark_titlebar(g_app.hwnd, g_app.dark_mode ? TRUE : FALSE);
    InvalidateRect(g_app.hwnd, NULL, TRUE);
}

static void layout_controls(int w, int h) {
    int pad = sc(8);
    int gap = sc(4);
    int top_h = sc(38);
    int ctrl_h = sc(24);
    int ctrl_y = sc(7);
    int status_h = sc(24);

    int w_browse  = sc(58);
    int w_scan    = sc(54);
    int w_view    = sc(66);
    int w_up      = sc(36);
    int w_theme   = sc(46);
    int w_reveal  = sc(54);
    int w_recycle = sc(58);
    int buttons_total = w_browse + w_scan + w_view + w_up + w_theme + w_reveal + w_recycle + gap * 6;

    int rem = w - pad * 2 - buttons_total - gap - sc(8);
    int w_filter = sc(120);
    int w_combo = sc(120);
    if (rem > sc(200)) {
        w_filter = (rem * 32) / 100;
        if (w_filter < sc(96)) w_filter = sc(96);
        if (w_filter > sc(220)) w_filter = sc(220);
        w_combo = rem - w_filter;
        if (w_combo < sc(100)) w_combo = sc(100);
    } else if (rem > 0) {
        w_combo = (rem * 55) / 100;
        w_filter = rem - w_combo;
    }

    int x = pad;
    MoveWindow(g_app.combo_drive, x, ctrl_y, w_combo, sc(240), TRUE); x += w_combo + gap;
    MoveWindow(g_app.btn_browse,  x, ctrl_y, w_browse,  ctrl_h, TRUE); x += w_browse  + gap;
    MoveWindow(g_app.btn_scan,    x, ctrl_y, w_scan,    ctrl_h, TRUE); x += w_scan    + gap;
    MoveWindow(g_app.btn_view,    x, ctrl_y, w_view,    ctrl_h, TRUE); x += w_view    + gap;
    MoveWindow(g_app.btn_up,      x, ctrl_y, w_up,      ctrl_h, TRUE); x += w_up      + gap;
    MoveWindow(g_app.btn_theme,   x, ctrl_y, w_theme,   ctrl_h, TRUE); x += w_theme   + gap;
    MoveWindow(g_app.btn_reveal,  x, ctrl_y, w_reveal,  ctrl_h, TRUE); x += w_reveal  + gap;
    MoveWindow(g_app.btn_recycle, x, ctrl_y, w_recycle, ctrl_h, TRUE); x += w_recycle + sc(8);
    MoveWindow(g_app.edit_filter, x, ctrl_y, w_filter,  ctrl_h, TRUE);

    int body_h = h - top_h - status_h;
    if (body_h < sc(100)) body_h = sc(100);
    int split_x = (w * 54) / 100;
    if (split_x < sc(220)) split_x = sc(220);

    g_app.chart_rect.left   = pad;
    g_app.chart_rect.top    = top_h + sc(4);
    g_app.chart_rect.right  = split_x - sc(4);
    g_app.chart_rect.bottom = top_h + body_h - sc(4);

    MoveWindow(g_app.listview, split_x + sc(4), top_h + sc(4), w - split_x - sc(12), body_h - sc(8), TRUE);
    SendMessageW(g_app.statusbar, WM_SIZE, 0, 0);
    layout_progress_bar(w);
    recompute_chart_layout();
}

static void start_scan_path(const WCHAR *path) {
    if (!path || !path[0]) return;
    if (g_app.scan_thread) {
        /* Previous thread still tearing down — queue cleanly instead of racing. */
        ds_free(g_app.queued_scan_path);
        g_app.queued_scan_path = wdup(path);
        InterlockedExchange(&g_app.cancel_flag, 1);
        update_status_text(L"Cancelling previous scan...");
        return;
    }

    ScanJob *job = (ScanJob *)ds_alloc(sizeof(ScanJob));
    if (!job) {
        update_status_text(L"Out of memory.");
        return;
    }
    job->root_path = wdup(path);
    if (!job->root_path) {
        ds_free(job);
        update_status_text(L"Out of memory.");
        return;
    }

    drain_live_packets();
    g_app.scan_gen++;
    job->gen = g_app.scan_gen;

    InterlockedExchange(&g_app.cancel_flag, 0);
    InterlockedExchange(&g_app.scan_running, 1);
    g_app.live_view_active = 1;
    g_app.hovered_node = -1;
    g_app.selected_node = -1;

    g_app.suppressing_lv_notify = 1;
    int prev_sel = ListView_GetNextItem(g_app.listview, -1, LVNI_SELECTED);
    if (prev_sel >= 0) {
        ListView_SetItemState(g_app.listview, prev_sel, 0, LVIS_SELECTED | LVIS_FOCUSED);
    }
    ListView_SetItemCountEx(g_app.listview, 0, 0);
    InvalidateRect(g_app.listview, NULL, TRUE);
    g_app.suppressing_lv_notify = 0;

    set_progress_bar_state(0, ds_is_drive_root_u16((const uint16_t *)path, NULL) ? 1ULL : 0ULL);
    recompute_chart_layout();
    SetWindowTextW(g_app.btn_scan, L"Stop");
    update_status_text(L"Scanning...");

    HANDLE h = CreateThread(NULL, 0, scan_worker_proc, job, 0, NULL);
    if (!h) {
        ds_free(job->root_path);
        ds_free(job);
        InterlockedExchange(&g_app.scan_running, 0);
        g_app.live_view_active = 0;
        set_progress_bar_hidden();
        SetWindowTextW(g_app.btn_scan, L"Scan");
        refresh_layout_and_list();
        update_status_text(L"Failed to start scan thread.");
        return;
    }
    g_app.scan_thread = h;
}

static void request_scan_path(const WCHAR *path) {
    if (!path || !path[0]) return;
    SetWindowTextW(g_app.combo_drive, path);
    if (g_app.scan_thread || g_app.scan_running) {
        ds_free(g_app.queued_scan_path);
        g_app.queued_scan_path = wdup(path);
        InterlockedExchange(&g_app.cancel_flag, 1);
        update_status_text(L"Cancelling previous scan...");
    } else {
        start_scan_path(path);
    }
}

static WCHAR *get_window_text_alloc(HWND ctrl) {
    int len = GetWindowTextLengthW(ctrl);
    if (len <= 0) return NULL;
    WCHAR *buf = (WCHAR *)ds_alloc_array((size_t)len + 1, sizeof(WCHAR));
    if (!buf) return NULL;
    GetWindowTextW(ctrl, buf, len + 1);
    return buf;
}

static int32_t get_selected_list_node(void) {
    if (g_app.live_view_active) return -1;
    int sel = ListView_GetNextItem(g_app.listview, -1, LVNI_SELECTED);
    if (sel >= 0 && sel < g_app.list_count) return g_app.list_nodes[sel];
    if (g_app.selected_node >= 0 && g_app.selected_node < g_app.arena.node_count) return g_app.selected_node;
    return -1;
}

static void navigate_up(void) {
    if (g_app.live_view_active) return;
    if (g_app.arena.node_count > 0 && g_app.current_dir > 0) {
        g_app.current_dir = g_app.arena.nodes[g_app.current_dir].parent;
        if (g_app.current_dir < 0) g_app.current_dir = 0;
        g_app.hovered_node = -1;
        g_app.selected_node = -1;
        refresh_layout_and_list();
    }
}

static void zoom_node(int32_t nid) {
    if (g_app.live_view_active) return;
    if (nid >= 0 && nid < g_app.arena.node_count && g_app.arena.nodes[nid].is_dir) {
        g_app.current_dir = nid;
        g_app.hovered_node = -1;
        g_app.selected_node = -1;
        refresh_layout_and_list();
    }
}

static void reveal_node(int32_t nid) {
    if (g_app.live_view_active || nid < 0 || nid >= g_app.arena.node_count) return;
    WCHAR *path = build_node_path_alloc(&g_app.arena, nid);
    if (!path) return;
    size_t plen = wlen(path);
    WCHAR *clean = (WCHAR *)ds_alloc_array(plen + 4, sizeof(WCHAR));
    if (clean) {
        ds_strip_extended_prefix_u16((const uint16_t *)path, (uint16_t *)clean, plen + 4);
        size_t clen = wlen(clean);
        size_t acap = clen + 20;
        WCHAR *arg = (WCHAR *)ds_alloc_array(acap, sizeof(WCHAR));
        if (arg) {
            wcopy(arg, acap, L"/select,\"");
            wcat(arg, acap, clean);
            wcat(arg, acap, L"\"");
            ShellExecuteW(g_app.hwnd, L"open", L"explorer.exe", arg, NULL, SW_SHOWNORMAL);
            ds_free(arg);
        }
        ds_free(clean);
    }
    ds_free(path);
}

static void copy_path_node(int32_t nid) {
    if (g_app.live_view_active || nid < 0 || nid >= g_app.arena.node_count) return;
    WCHAR *path = build_node_path_alloc(&g_app.arena, nid);
    if (!path) return;
    size_t bytes = (wlen(path) + 1) * sizeof(WCHAR);
    HGLOBAL hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
    if (hmem) {
        void *dst = GlobalLock(hmem);
        if (dst) {
            memcpy(dst, path, bytes);
            GlobalUnlock(hmem);
            if (OpenClipboard(g_app.hwnd)) {
                EmptyClipboard();
                if (!SetClipboardData(CF_UNICODETEXT, hmem)) {
                    GlobalFree(hmem);
                }
                CloseClipboard();
                update_status_text(L"Copied path to clipboard.");
            } else {
                GlobalFree(hmem);
            }
        } else {
            GlobalFree(hmem);
        }
    }
    ds_free(path);
}

static int is_windows_root_match(const WCHAR *path) {
    WCHAR win_dir[MAX_PATH + 4];
    UINT wl = GetWindowsDirectoryW(win_dir, MAX_PATH);
    if (wl == 0 || wl >= MAX_PATH) return 0;
    while (wl > 3 && (win_dir[wl - 1] == L'\\' || win_dir[wl - 1] == L'/')) win_dir[--wl] = 0;

    WCHAR *norm = wdup(path);
    if (!norm) return 0;
    size_t nl = wlen(norm);
    while (nl > 3 && (norm[nl - 1] == L'\\' || norm[nl - 1] == L'/')) norm[--nl] = 0;
    int eq = (wicmp(norm, win_dir) == 0);
    ds_free(norm);
    return eq;
}

static void recycle_node(int32_t nid) {
    if (g_app.live_view_active || nid <= 0 || nid >= g_app.arena.node_count) return;
    WCHAR *path = build_node_path_alloc(&g_app.arena, nid);
    if (!path) return;

    if (ds_is_protected_win_path_u16((const uint16_t *)path) || is_windows_root_match(path)) {
        MessageBoxW(
            g_app.hwnd,
            L"Protected system roots and folders cannot be moved to the Recycle Bin.",
            L"Protected Path",
            MB_OK | MB_ICONWARNING
        );
        ds_free(path);
        return;
    }

    size_t plen = wlen(path);
    if (plen > 259u) {
        MessageBoxW(
            g_app.hwnd,
            L"Path exceeds the 259-character Windows Shell Recycle Bin limit. Use Show in Explorer instead.",
            L"Path Too Long",
            MB_OK | MB_ICONWARNING
        );
        ds_free(path);
        return;
    }

    if (wicontains(path, L"\\onedrive") || wicontains(path, L"\\dropbox") ||
        wicontains(path, L"\\google drive") || wicontains(path, L"\\iclouddrive")) {
        int ans = MessageBoxW(
            g_app.hwnd,
            L"This item is inside a cloud-synced folder. Moving it to the Recycle Bin may also delete synced cloud copies.\n\nContinue?",
            L"Cloud-Synced Folder Warning",
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2
        );
        if (ans != IDYES) {
            ds_free(path);
            return;
        }
    }

    WCHAR *dbl_nul = (WCHAR *)ds_alloc_array(plen + 2, sizeof(WCHAR));
    if (!dbl_nul) {
        ds_free(path);
        return;
    }
    memcpy(dbl_nul, path, plen * sizeof(WCHAR));
    dbl_nul[plen] = 0;
    dbl_nul[plen + 1] = 0;

    SHFILEOPSTRUCTW op;
    memset(&op, 0, sizeof(op));
    op.hwnd = g_app.hwnd;
    op.wFunc = FO_DELETE;
    op.pFrom = dbl_nul;
    op.fFlags = FOF_ALLOWUNDO;

    int res = SHFileOperationW(&op);
    if (res == 0 && !op.fAnyOperationsAborted) {
        ds_prune_node_live(g_app.arena.nodes, nid);
        if (g_app.hovered_node == nid) g_app.hovered_node = -1;
        if (g_app.selected_node == nid) g_app.selected_node = -1;
        refresh_layout_and_list();
    } else if (res != 0 && !op.fAnyOperationsAborted) {
        WCHAR err[256];
        wsprintfW(err, L"Could not move item to the Recycle Bin (code 0x%X).", (unsigned)res);
        MessageBoxW(g_app.hwnd, err, L"Recycle Bin Error", MB_OK | MB_ICONERROR);
    }

    ds_free(dbl_nul);
    ds_free(path);
}

static void show_context_menu(HWND hwnd, int32_t nid, POINT screen_pt) {
    if (nid < 0 || nid >= g_app.arena.node_count) return;
    HMENU menu = CreatePopupMenu();
    if (!menu) return;

    if (g_app.arena.nodes[nid].is_dir) {
        AppendMenuW(menu, MF_STRING, IDM_CTX_ZOOM, L"Zoom In\tEnter");
    }
    AppendMenuW(menu, MF_STRING, IDM_CTX_REVEAL, L"Show in Explorer");
    AppendMenuW(menu, MF_STRING, IDM_CTX_COPY, L"Copy Path\tCtrl+C");
    if (nid > 0) {
        AppendMenuW(menu, MF_SEPARATOR, 0, NULL);
        AppendMenuW(menu, MF_STRING, IDM_CTX_RECYCLE, L"Move to Recycle Bin\tDel");
    }

    SetForegroundWindow(hwnd);
    UINT cmd = (UINT)TrackPopupMenu(
        menu, TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
        screen_pt.x, screen_pt.y, 0, hwnd, NULL
    );
    DestroyMenu(menu);

    switch (cmd) {
    case IDM_CTX_ZOOM:    zoom_node(nid); break;
    case IDM_CTX_REVEAL:  reveal_node(nid); break;
    case IDM_CTX_COPY:    copy_path_node(nid); break;
    case IDM_CTX_RECYCLE: recycle_node(nid); break;
    }
}

static void rescan_current_root(void) {
    if (g_app.arena.root_path && g_app.arena.root_path[0]) {
        WCHAR *root_copy = wdup(g_app.arena.root_path);
        if (root_copy) {
            request_scan_path(root_copy);
            ds_free(root_copy);
        }
    } else {
        WCHAR *target = get_window_text_alloc(g_app.combo_drive);
        if (target) {
            request_scan_path(target);
            ds_free(target);
        }
    }
}

static void handle_escape_action(void) {
    if (g_app.scan_running || g_app.scan_thread) {
        ds_free(g_app.queued_scan_path);
        g_app.queued_scan_path = NULL;
        InterlockedExchange(&g_app.cancel_flag, 1);
        update_status_text(L"Cancelling scan...");
    } else if (g_app.filter_text[0]) {
        g_app.filter_text[0] = 0;
        SetWindowTextW(g_app.edit_filter, L"");
        refresh_layout_and_list();
    }
}

static int32_t hit_test_chart(int mx, int my) {
    if (g_app.live_view_active) return -1;
    if (mx < g_app.chart_rect.left || mx > g_app.chart_rect.right ||
        my < g_app.chart_rect.top || my > g_app.chart_rect.bottom) {
        return -1;
    }
    if (g_app.view_mode == 0) {
        int hit = ds_hit_test_sunburst(
            g_app.arcs, g_app.arc_count,
            g_app.sb_cx, g_app.sb_cy, g_app.sb_inner_r, g_app.sb_ring_w, 4,
            (double)mx, (double)my
        );
        if (hit == -2) return -2;
        return (hit >= 0) ? g_app.arcs[hit].node_idx : -1;
    }
    for (int i = 0; i < g_app.rect_count; i++) {
        const DsRect *r = &g_app.rects[i];
        if (mx >= r->x && mx < r->x + r->w && my >= r->y && my < r->y + r->h) {
            return r->node_idx;
        }
    }
    return -1;
}

static void handle_browse_command(HWND hwnd) {
    BROWSEINFOW bi;
    memset(&bi, 0, sizeof(bi));
    bi.hwndOwner = hwnd;
    bi.lpszTitle = L"Choose a folder to scan";
    bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
    LPITEMIDLIST pidl = SHBrowseForFolderW(&bi);
    if (pidl) {
        WCHAR *chosen = (WCHAR *)ds_alloc_array(32768, sizeof(WCHAR));
        if (chosen && SHGetPathFromIDListW(pidl, chosen) && chosen[0]) {
            request_scan_path(chosen);
        }
        ds_free(chosen);
        CoTaskMemFree(pidl);
    }
}

static void normalize_and_request_scan_path(const WCHAR *raw_path) {
    if (!raw_path || !raw_path[0]) return;
    WCHAR *resolved = NULL;
    DWORD need = GetFullPathNameW(raw_path, 0, NULL, NULL);
    if (need > 0) {
        resolved = (WCHAR *)ds_alloc_array((size_t)need + 2, sizeof(WCHAR));
        if (resolved) {
            DWORD got = GetFullPathNameW(raw_path, need + 1, resolved, NULL);
            if (got == 0) {
                ds_free(resolved);
                resolved = NULL;
            }
        }
    }
    const WCHAR *use_path = resolved ? resolved : raw_path;
    WCHAR *work = wdup(use_path);
    ds_free(resolved);
    if (!work) return;

    WCHAR *ext = NULL;
    size_t ext_cap = 0;
    const WCHAR *attr_path = to_extended_path_into(work, &ext, &ext_cap) ? ext : work;
    DWORD attrs = GetFileAttributesW(attr_path);
    ds_free(ext);
    if (attrs != INVALID_FILE_ATTRIBUTES && !(attrs & FILE_ATTRIBUTE_DIRECTORY)) {
        size_t l = wlen(work);
        while (l > 3 && work[l - 1] != L'\\' && work[l - 1] != L'/') l--;
        if (l > 3) work[l - 1] = 0;
        else if (l == 3) work[l] = 0;
    }
    request_scan_path(work);
    ds_free(work);
}

static void handle_drop_files(HDROP hdrop) {
    UINT chars = DragQueryFileW(hdrop, 0, NULL, 0);
    if (chars > 0) {
        WCHAR *dropped = (WCHAR *)ds_alloc_array((size_t)chars + 2, sizeof(WCHAR));
        if (dropped) {
            if (DragQueryFileW(hdrop, 0, dropped, chars + 1) > 0) {
                normalize_and_request_scan_path(dropped);
            }
            ds_free(dropped);
        }
    }
    DragFinish(hdrop);
}

/* ============================================================================
 * Main Window Procedure
 * ============================================================================ */

static LRESULT CALLBACK main_wnd_proc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    switch (msg) {
    case WM_CREATE: {
        g_app.hwnd = hwnd;
        g_app.dpi = get_window_dpi(hwnd);
        g_app.sort_col = 1;
        g_app.sort_asc = 0;
        g_app.dark_mode = 1;
        g_app.hovered_node = -1;
        g_app.selected_node = -1;

        recreate_fonts();

        g_app.combo_drive = CreateWindowExW(0, L"COMBOBOX", NULL,
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | CBS_DROPDOWN | CBS_AUTOHSCROLL,
            0, 0, 0, 0, hwnd, (HMENU)ID_COMBO_DRIVE, NULL, NULL);
        g_app.btn_browse  = CreateWindowExW(0, L"BUTTON", L"Browse",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON,
            0, 0, 0, 0, hwnd, (HMENU)ID_BTN_BROWSE, NULL, NULL);
        g_app.btn_scan    = CreateWindowExW(0, L"BUTTON", L"Scan",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON,
            0, 0, 0, 0, hwnd, (HMENU)ID_BTN_SCAN, NULL, NULL);
        g_app.btn_view    = CreateWindowExW(0, L"BUTTON", L"Treemap",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON,
            0, 0, 0, 0, hwnd, (HMENU)ID_BTN_VIEW, NULL, NULL);
        g_app.btn_up      = CreateWindowExW(0, L"BUTTON", L"Up",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON,
            0, 0, 0, 0, hwnd, (HMENU)ID_BTN_UP, NULL, NULL);
        g_app.btn_theme   = CreateWindowExW(0, L"BUTTON", L"Light",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON,
            0, 0, 0, 0, hwnd, (HMENU)ID_BTN_THEME, NULL, NULL);
        g_app.btn_reveal  = CreateWindowExW(0, L"BUTTON", L"Reveal",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON,
            0, 0, 0, 0, hwnd, (HMENU)ID_BTN_REVEAL, NULL, NULL);
        g_app.btn_recycle = CreateWindowExW(0, L"BUTTON", L"Recycle",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON,
            0, 0, 0, 0, hwnd, (HMENU)ID_BTN_RECYCLE, NULL, NULL);
        g_app.edit_filter = CreateWindowExW(WS_EX_CLIENTEDGE, L"EDIT", NULL,
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL,
            0, 0, 0, 0, hwnd, (HMENU)ID_EDIT_FILTER, NULL, NULL);
        SendMessageW(g_app.edit_filter, EM_SETCUEBANNER, FALSE, (LPARAM)L"Filter");

        g_app.listview = CreateWindowExW(WS_EX_CLIENTEDGE, WC_LISTVIEWW, NULL,
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS | LVS_OWNERDATA,
            0, 0, 0, 0, hwnd, (HMENU)ID_LISTVIEW, NULL, NULL);
        ListView_SetExtendedListViewStyle(g_app.listview, LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER);

        LVCOLUMNW col;
        memset(&col, 0, sizeof(col));
        col.mask = LVCF_TEXT | LVCF_WIDTH | LVCF_FMT;
        col.fmt = LVCFMT_LEFT;  col.cx = sc(196); col.pszText = (LPWSTR)L"Name";    ListView_InsertColumn(g_app.listview, 0, &col);
        col.fmt = LVCFMT_RIGHT; col.cx = sc(78);  col.pszText = (LPWSTR)L"Size";    ListView_InsertColumn(g_app.listview, 1, &col);
        col.fmt = LVCFMT_RIGHT; col.cx = sc(78);  col.pszText = (LPWSTR)L"On Disk"; ListView_InsertColumn(g_app.listview, 2, &col);
        col.fmt = LVCFMT_RIGHT; col.cx = sc(62);  col.pszText = (LPWSTR)L"Files";   ListView_InsertColumn(g_app.listview, 3, &col);
        col.fmt = LVCFMT_RIGHT; col.cx = sc(54);  col.pszText = (LPWSTR)L"Share";   ListView_InsertColumn(g_app.listview, 4, &col);

        g_app.statusbar = CreateWindowExW(0, STATUSCLASSNAMEW, L"DirStat Classic — Ready",
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | SBARS_SIZEGRIP,
            0, 0, 0, 0, hwnd, (HMENU)ID_STATUSBAR, NULL, NULL);
        g_app.progressbar = CreateWindowExW(0, PROGRESS_CLASSW, NULL,
            WS_CHILD | PBS_SMOOTH,
            0, 0, 0, 0, g_app.statusbar, (HMENU)ID_PROGRESSBAR, NULL, NULL);

        apply_fonts_to_controls();
        update_header_sort_indicator();
        populate_drives(g_app.combo_drive);
        apply_theme_to_controls();
        DragAcceptFiles(hwnd, TRUE);
        return 0;
    }

    case WM_GETMINMAXINFO: {
        MINMAXINFO *mmi = (MINMAXINFO *)lp;
        mmi->ptMinTrackSize.x = sc(640);
        mmi->ptMinTrackSize.y = sc(420);
        return 0;
    }

    case WM_DPICHANGED: {
        UINT new_dpi = HIWORD(wp);
        if (new_dpi >= 48u && new_dpi <= 960u) {
            g_app.dpi = new_dpi;
            recreate_fonts();
            apply_fonts_to_controls();
            apply_listview_column_widths();
        }
        const RECT *sug = (const RECT *)lp;
        if (sug) {
            SetWindowPos(
                hwnd, NULL, sug->left, sug->top,
                sug->right - sug->left, sug->bottom - sug->top,
                SWP_NOZORDER | SWP_NOACTIVATE
            );
        }
        RECT cr;
        GetClientRect(hwnd, &cr);
        layout_controls(cr.right - cr.left, cr.bottom - cr.top);
        return 0;
    }

    case WM_SIZE:
        layout_controls(LOWORD(lp), HIWORD(lp));
        return 0;

    case WM_ERASEBKGND:
        return 1;

    case WM_DROPFILES:
        handle_drop_files((HDROP)wp);
        return 0;

    case WM_COMMAND:
        switch (LOWORD(wp)) {
        case ID_BTN_BROWSE:
            handle_browse_command(hwnd);
            return 0;
        case ID_BTN_SCAN:
            if (g_app.scan_running || g_app.scan_thread) {
                ds_free(g_app.queued_scan_path);
                g_app.queued_scan_path = NULL;
                InterlockedExchange(&g_app.cancel_flag, 1);
                update_status_text(L"Cancelling scan...");
            } else {
                WCHAR *target = get_window_text_alloc(g_app.combo_drive);
                if (target) {
                    start_scan_path(target);
                    ds_free(target);
                }
            }
            return 0;
        case ID_BTN_VIEW:
            g_app.view_mode = 1 - g_app.view_mode;
            SetWindowTextW(g_app.btn_view, g_app.view_mode == 0 ? L"Treemap" : L"Sunburst");
            recompute_chart_layout();
            return 0;
        case ID_BTN_UP:
            navigate_up();
            return 0;
        case ID_BTN_THEME:
            g_app.dark_mode = 1 - g_app.dark_mode;
            apply_theme_to_controls();
            return 0;
        case ID_BTN_REVEAL:
            reveal_node(get_selected_list_node());
            return 0;
        case ID_BTN_RECYCLE:
            recycle_node(get_selected_list_node());
            return 0;
        case ID_EDIT_FILTER:
            if (HIWORD(wp) == EN_CHANGE) {
                GetWindowTextW(g_app.edit_filter, g_app.filter_text, 256);
                if (!g_app.live_view_active) {
                    refresh_layout_and_list();
                }
            }
            return 0;
        }
        break;

    case WM_NOTIFY: {
        NMHDR *hdr = (NMHDR *)lp;
        if (hdr->idFrom == ID_LISTVIEW) {
            switch (hdr->code) {
            case LVN_GETDISPINFOW: {
                NMLVDISPINFOW *di = (NMLVDISPINFOW *)lp;
                if (!(di->item.mask & LVIF_TEXT) || !di->item.pszText || di->item.cchTextMax <= 0) {
                    return 0;
                }
                int row = di->item.iItem;
                int col = di->item.iSubItem;
                WCHAR *dst = di->item.pszText;
                int cap = di->item.cchTextMax;
                dst[0] = 0;

                if (g_app.live_view_active) {
                    const LiveProgressPacket *pkt = g_app.live_view_pkt;
                    if (!pkt || row < 0 || row >= pkt->branch_count) return 0;
                    const DsLiveBranchSnap *b = &pkt->branches[row];
                    switch (col) {
                    case 0:
                        if (b->is_overflow) {
                            wcopy(dst, (size_t)cap, L"(Other items)");
                        } else {
                            wcopy(dst, (size_t)cap, b->is_dir ? L"[DIR] " : L"");
                            wcat(dst, (size_t)cap, (const WCHAR *)b->name);
                        }
                        break;
                    case 1:
                        format_bytes_w(b->size, dst, cap);
                        break;
                    case 2:
                        format_bytes_w(b->allocated, dst, cap);
                        break;
                    case 3:
                        format_u32_w(b->is_dir ? b->files : 1u, dst, cap);
                        break;
                    case 4: {
                        uint32_t pct10 = ds_calc_share_permille(b->size, pkt->total_bytes);
                        WCHAR pbuf[32];
                        wsprintfW(pbuf, L"%u.%u%%", pct10 / 10u, pct10 % 10u);
                        wcopy(dst, (size_t)cap, pbuf);
                        break;
                    }
                    }
                    return 0;
                }

                if (g_app.arena.node_count <= 0 || g_app.current_dir < 0 ||
                    g_app.current_dir >= g_app.arena.node_count ||
                    row < 0 || row >= g_app.list_count) {
                    return 0;
                }
                int32_t cid = g_app.list_nodes[row];
                if (cid < 0 || cid >= g_app.arena.node_count) return 0;
                const DsNode *root = &g_app.arena.nodes[g_app.current_dir];
                const DsNode *cn = &g_app.arena.nodes[cid];

                switch (col) {
                case 0:
                    wcopy(dst, (size_t)cap, cn->is_dir ? L"[DIR] " : L"");
                    wcat(dst, (size_t)cap, g_app.arena.names + cn->name_off);
                    if (cn->is_cloud) wcat(dst, (size_t)cap, L" (Cloud)");
                    break;
                case 1:
                    format_bytes_w(cn->size, dst, cap);
                    break;
                case 2:
                    format_bytes_w(cn->allocated, dst, cap);
                    break;
                case 3:
                    if (cn->is_dir) format_u32_w(cn->file_count, dst, cap);
                    else wcopy(dst, (size_t)cap, L"1");
                    break;
                case 4: {
                    uint32_t pct10 = ds_calc_share_permille(cn->size, root->size);
                    WCHAR pbuf[32];
                    wsprintfW(pbuf, L"%u.%u%%", pct10 / 10u, pct10 % 10u);
                    wcopy(dst, (size_t)cap, pbuf);
                    break;
                }
                }
                return 0;
            }
            case NM_DBLCLK:
                zoom_node(get_selected_list_node());
                return 0;
            case NM_RCLICK: {
                if (g_app.live_view_active) return 0;
                NMITEMACTIVATE *ia = (NMITEMACTIVATE *)lp;
                int32_t nid = -1;
                if (ia->iItem >= 0 && ia->iItem < g_app.list_count) {
                    nid = g_app.list_nodes[ia->iItem];
                    g_app.selected_node = nid;
                    InvalidateRect(hwnd, &g_app.chart_rect, FALSE);
                } else {
                    nid = get_selected_list_node();
                }
                if (nid >= 0) {
                    POINT pt;
                    GetCursorPos(&pt);
                    show_context_menu(hwnd, nid, pt);
                }
                return 0;
            }
            case LVN_ITEMCHANGED:
                if (!g_app.suppressing_lv_notify && !g_app.live_view_active) {
                    NMLISTVIEW *lv = (NMLISTVIEW *)lp;
                    if ((lv->uChanged & LVIF_STATE) && (lv->uNewState & LVIS_SELECTED) &&
                        lv->iItem >= 0 && lv->iItem < g_app.list_count) {
                        g_app.selected_node = g_app.list_nodes[lv->iItem];
                        update_status_for_node(g_app.selected_node, 0);
                        InvalidateRect(hwnd, &g_app.chart_rect, FALSE);
                    }
                }
                return 0;
            case LVN_COLUMNCLICK: {
                NMLISTVIEW *lv = (NMLISTVIEW *)lp;
                int col = lv->iSubItem;
                if (col == g_app.sort_col) {
                    g_app.sort_asc = 1 - g_app.sort_asc;
                } else {
                    g_app.sort_col = col;
                    g_app.sort_asc = (col == 0) ? 1 : 0; /* Name defaults asc; numbers default desc */
                }
                if (g_app.live_view_active) {
                    update_header_sort_indicator();
                } else {
                    refresh_layout_and_list();
                }
                return 0;
            }
            case LVN_KEYDOWN: {
                NMLVKEYDOWN *kd = (NMLVKEYDOWN *)lp;
                if (kd->wVKey == VK_RETURN) {
                    zoom_node(get_selected_list_node());
                    return 0;
                }
                if (kd->wVKey == VK_BACK) {
                    navigate_up();
                    return 0;
                }
                if (kd->wVKey == VK_DELETE) {
                    recycle_node(get_selected_list_node());
                    return 0;
                }
                break;
            }
            }
        }
        break;
    }

    case WM_KEYDOWN: {
        int ctrl = (GetKeyState(VK_CONTROL) & 0x8000) != 0;
        if (wp == VK_RETURN) {
            zoom_node(get_selected_list_node());
            return 0;
        }
        if (wp == VK_BACK) {
            navigate_up();
            return 0;
        }
        if (wp == VK_DELETE) {
            recycle_node(get_selected_list_node());
            return 0;
        }
        if (wp == VK_ESCAPE) {
            handle_escape_action();
            return 0;
        }
        if (wp == VK_F5) {
            rescan_current_root();
            return 0;
        }
        if (ctrl && (wp == 'C' || wp == 'c')) {
            copy_path_node(get_selected_list_node());
            return 0;
        }
        if (ctrl && (wp == 'F' || wp == 'f')) {
            SetFocus(g_app.edit_filter);
            SendMessageW(g_app.edit_filter, EM_SETSEL, 0, -1);
            return 0;
        }
        break;
    }

    case WM_MOUSEMOVE: {
        int mx = (int)(short)LOWORD(lp);
        int my = (int)(short)HIWORD(lp);
        int32_t hit = hit_test_chart(mx, my);
        int32_t next_hover = (hit >= 0) ? hit : -1;
        if (next_hover != g_app.hovered_node) {
            g_app.hovered_node = next_hover;
            InvalidateRect(hwnd, &g_app.chart_rect, FALSE);
            if (next_hover >= 0) {
                update_status_for_node(next_hover, 0);
            } else if (g_app.arena.node_count > 0) {
                update_status_for_node(g_app.current_dir, 1);
            }
        }
        return 0;
    }

    case WM_LBUTTONUP: {
        int mx = (int)(short)LOWORD(lp);
        int my = (int)(short)HIWORD(lp);
        int32_t hit = hit_test_chart(mx, my);
        if (hit == -2) {
            navigate_up();
        } else if (hit >= 0) {
            g_app.selected_node = hit;
            select_node_in_list(hit);
            SetFocus(g_app.listview);
            update_status_for_node(hit, 0);
            InvalidateRect(hwnd, &g_app.chart_rect, FALSE);
        } else if (mx >= g_app.chart_rect.left && mx <= g_app.chart_rect.right &&
                   my >= g_app.chart_rect.top && my <= g_app.chart_rect.bottom) {
            SetFocus(hwnd);
        }
        return 0;
    }

    case WM_LBUTTONDBLCLK: {
        int mx = (int)(short)LOWORD(lp);
        int my = (int)(short)HIWORD(lp);
        int32_t hit = hit_test_chart(mx, my);
        if (hit == -2) {
            navigate_up();
        } else if (hit >= 0 && g_app.arena.nodes[hit].is_dir) {
            zoom_node(hit);
        }
        return 0;
    }

    case WM_RBUTTONUP: {
        int mx = (int)(short)LOWORD(lp);
        int my = (int)(short)HIWORD(lp);
        int32_t hit = hit_test_chart(mx, my);
        if (hit >= 0) {
            g_app.selected_node = hit;
            select_node_in_list(hit);
            update_status_for_node(hit, 0);
            InvalidateRect(hwnd, &g_app.chart_rect, FALSE);
            POINT pt = { mx, my };
            ClientToScreen(hwnd, &pt);
            show_context_menu(hwnd, hit, pt);
        }
        return 0;
    }

    case WM_SCAN_PROGRESS: {
        LiveProgressPacket *pkt = (LiveProgressPacket *)(uintptr_t)InterlockedExchange(&g_app.live_pkt, 0);
        if (!pkt) return 0;
        if (pkt->gen != g_app.scan_gen || !g_app.scan_running) {
            ds_free(pkt);
            return 0;
        }
        ds_free(g_app.live_view_pkt);
        g_app.live_view_pkt = pkt;
        g_app.live_view_active = 1;

        set_progress_bar_state(pkt->total_alloc, pkt->vol_used_bytes);

        g_app.suppressing_lv_notify = 1;
        ListView_SetItemCountEx(
            g_app.listview, pkt->branch_count,
            LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL
        );
        InvalidateRect(g_app.listview, NULL, FALSE);
        g_app.suppressing_lv_notify = 0;

        recompute_chart_layout();

        WCHAR fbuf[24], sbuf[32], prefix[128], status[420];
        format_u32_w(pkt->total_files, fbuf, 24);
        format_bytes_w(pkt->total_bytes, sbuf, 32);
        if (pkt->vol_used_bytes > 0) {
            uint32_t pct = ds_calc_progress_permille(pkt->total_alloc, pkt->vol_used_bytes) / 10u;
            wsprintfW(prefix, L"Scanning: %s files, %s (%u%%)", fbuf, sbuf, pct);
        } else {
            wsprintfW(prefix, L"Scanning: %s files, %s", fbuf, sbuf);
        }
        wcopy(status, 420, prefix);
        if (pkt->cur_path[0]) {
            wcat(status, 420, L" \x2014 ");
            wcat(status, 420, pkt->cur_path);
        }
        update_status_text(status);
        return 0;
    }

    case WM_SCAN_DONE: {
        ScanArena *done_arena = (ScanArena *)lp;
        if ((uint32_t)wp != g_app.scan_gen) {
            if (done_arena) {
                arena_free(done_arena);
                ds_free(done_arena);
            }
            return 0;
        }
        if (g_app.scan_thread) {
            WaitForSingleObject(g_app.scan_thread, INFINITE);
            CloseHandle(g_app.scan_thread);
            g_app.scan_thread = NULL;
        }
        InterlockedExchange(&g_app.scan_running, 0);
        drain_live_packets();
        g_app.live_view_active = 0;
        set_progress_bar_hidden();
        SetWindowTextW(g_app.btn_scan, L"Scan");

        if (g_app.queued_scan_path) {
            if (done_arena) {
                arena_free(done_arena);
                ds_free(done_arena);
            }
            WCHAR *next_path = g_app.queued_scan_path;
            g_app.queued_scan_path = NULL;
            start_scan_path(next_path);
            ds_free(next_path);
            return 0;
        }

        if (done_arena) {
            arena_free(&g_app.arena);
            g_app.arena = *done_arena;
            ds_free(done_arena);
            g_app.current_dir = 0;
            g_app.hovered_node = -1;
            g_app.selected_node = -1;
            refresh_layout_and_list();
        } else {
            refresh_layout_and_list();
            update_status_text(L"Scan cancelled.");
        }
        return 0;
    }

    case WM_PAINT: {
        PAINTSTRUCT ps;
        HDC hdc = BeginPaint(hwnd, &ps);
        RECT cr;
        GetClientRect(hwnd, &cr);

        int cw = g_app.chart_rect.right - g_app.chart_rect.left;
        int ch = g_app.chart_rect.bottom - g_app.chart_rect.top;
        if (cw > 0 && ch > 0) {
            HDC mem = CreateCompatibleDC(hdc);
            HBITMAP bmp = CreateCompatibleBitmap(hdc, cw, ch);
            if (mem && bmp) {
                HBITMAP old_bmp = (HBITMAP)SelectObject(mem, bmp);
                if (g_app.view_mode == 0) {
                    draw_sunburst_gdi(mem, g_app.chart_rect.left, g_app.chart_rect.top, cw, ch);
                } else {
                    draw_treemap_gdi(mem, g_app.chart_rect.left, g_app.chart_rect.top, cw, ch);
                }
                BitBlt(hdc, g_app.chart_rect.left, g_app.chart_rect.top, cw, ch, mem, 0, 0, SRCCOPY);
                SelectObject(mem, old_bmp);
            }
            if (bmp) DeleteObject(bmp);
            if (mem) DeleteDC(mem);
            ExcludeClipRect(hdc, g_app.chart_rect.left, g_app.chart_rect.top, g_app.chart_rect.right, g_app.chart_rect.bottom);
        }

        HBRUSH wbg = CreateSolidBrush(g_app.dark_mode ? RGB(0x16, 0x1b, 0x22) : RGB(0xf2, 0xf4, 0xf7));
        FillRect(hdc, &cr, wbg);
        DeleteObject(wbg);
        EndPaint(hwnd, &ps);
        return 0;
    }

    case WM_DESTROY: {
        ds_free(g_app.queued_scan_path);
        g_app.queued_scan_path = NULL;
        InterlockedExchange(&g_app.cancel_flag, 1);
        if (g_app.scan_thread) {
            WaitForSingleObject(g_app.scan_thread, 5000);
            CloseHandle(g_app.scan_thread);
            g_app.scan_thread = NULL;
        }
        /* Drain any queued WM_SCAN_DONE / WM_SCAN_PROGRESS and live packets cleanly. */
        MSG dm;
        while (PeekMessageW(&dm, hwnd, WM_SCAN_DONE, WM_SCAN_DONE, PM_REMOVE)) {
            ScanArena *stale = (ScanArena *)dm.lParam;
            if (stale) {
                arena_free(stale);
                ds_free(stale);
            }
        }
        while (PeekMessageW(&dm, hwnd, WM_SCAN_PROGRESS, WM_SCAN_PROGRESS, PM_REMOVE)) {
        }
        drain_live_packets();
        arena_free(&g_app.arena);
        ds_free(g_app.list_nodes);
        ds_free(g_app.chart_children);
        ds_free(g_app.arcs);
        ds_free(g_app.rects);
        ds_free(g_app.sb_scratch);
        if (g_app.ui_font) DeleteObject(g_app.ui_font);
        if (g_app.bold_font) DeleteObject(g_app.bold_font);
        if (g_app.small_font) DeleteObject(g_app.small_font);
        PostQuitMessage(0);
        return 0;
    }
    }
    return DefWindowProcW(hwnd, msg, wp, lp);
}

/* ============================================================================
 * Global Accelerator Dispatch & Entry Point
 * ============================================================================ */

static int handle_global_shortcut(const MSG *m) {
    if (m->message != WM_KEYDOWN) return 0;

    int ctrl = (GetKeyState(VK_CONTROL) & 0x8000) != 0;
    HWND focus = GetFocus();
    int in_text_edit = (focus == g_app.edit_filter || IsChild(g_app.combo_drive, focus));

    if (ctrl && (m->wParam == 'F' || m->wParam == 'f')) {
        SetFocus(g_app.edit_filter);
        SendMessageW(g_app.edit_filter, EM_SETSEL, 0, -1);
        return 1;
    }
    if (ctrl && (m->wParam == 'C' || m->wParam == 'c') && !in_text_edit) {
        copy_path_node(get_selected_list_node());
        return 1;
    }
    if (m->wParam == VK_F5) {
        rescan_current_root();
        return 1;
    }
    if (m->wParam == VK_ESCAPE) {
        handle_escape_action();
        return 1;
    }
    if (m->wParam == VK_RETURN && IsChild(g_app.combo_drive, focus)) {
        WCHAR *target = get_window_text_alloc(g_app.combo_drive);
        if (target) {
            request_scan_path(target);
            ds_free(target);
        }
        return 1;
    }
    return 0;
}

static void parse_cli_initial_path(void) {
    int argc = 0;
    LPWSTR *argv = CommandLineToArgvW(GetCommandLineW(), &argc);
    if (!argv) return;
    for (int i = 1; i < argc; i++) {
        if (argv[i] && argv[i][0] && argv[i][0] != L'-') {
            normalize_and_request_scan_path(argv[i]);
            break;
        }
    }
    LocalFree(argv);
}

void __stdcall WinMainCRTStartup(void) {
    g_heap = GetProcessHeap();
    SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX);

    HRESULT co_hr = CoInitializeEx(NULL, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    HINSTANCE hInst = GetModuleHandleW(NULL);

    g_app.arcs = (DsArc *)ds_alloc_array(DS_MAX_ARCS, sizeof(DsArc));
    g_app.rects = (DsRect *)ds_alloc_array(DS_MAX_RECTS, sizeof(DsRect));
    g_app.sb_scratch = (DsSunburstFrame *)ds_alloc_array(DS_SB_STACK_CAP, sizeof(DsSunburstFrame));
    if (!g_app.arcs || !g_app.rects || !g_app.sb_scratch) {
        if (SUCCEEDED(co_hr)) CoUninitialize();
        ExitProcess(1);
    }

    INITCOMMONCONTROLSEX icc = { sizeof(icc), ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES | ICC_PROGRESS_CLASS };
    InitCommonControlsEx(&icc);

    HICON big_icon = (HICON)LoadImageW(hInst, MAKEINTRESOURCEW(IDI_APP_ICON), IMAGE_ICON, 0, 0, LR_DEFAULTSIZE | LR_SHARED);
    if (!big_icon) big_icon = LoadIconW(NULL, IDI_APPLICATION);
    HICON small_icon = (HICON)LoadImageW(hInst, MAKEINTRESOURCEW(IDI_APP_ICON), IMAGE_ICON, 16, 16, LR_SHARED);

    WNDCLASSW wc;
    memset(&wc, 0, sizeof(wc));
    wc.style = CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS;
    wc.lpfnWndProc = main_wnd_proc;
    wc.hInstance = hInst;
    wc.hCursor = LoadCursorW(NULL, IDC_ARROW);
    wc.hIcon = big_icon;
    wc.lpszClassName = L"DirStatClassicWnd";
    RegisterClassW(&wc);

    UINT init_dpi = get_window_dpi(NULL);
    g_app.dpi = init_dpi;
    int init_w = MulDiv(1120, (int)init_dpi, 96);
    int init_h = MulDiv(720, (int)init_dpi, 96);

    HWND hwnd = CreateWindowExW(
        0, L"DirStatClassicWnd", L"DirStat — Windows Storage Analyzer",
        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
        CW_USEDEFAULT, CW_USEDEFAULT, init_w, init_h,
        NULL, NULL, hInst, NULL
    );

    if (hwnd) {
        if (big_icon) SendMessageW(hwnd, WM_SETICON, ICON_BIG, (LPARAM)big_icon);
        if (small_icon) SendMessageW(hwnd, WM_SETICON, ICON_SMALL, (LPARAM)small_icon);
        ShowWindow(hwnd, SW_SHOWDEFAULT);
        UpdateWindow(hwnd);
        parse_cli_initial_path();

        MSG m;
        while (GetMessageW(&m, NULL, 0, 0) > 0) {
            if (!handle_global_shortcut(&m)) {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        if (SUCCEEDED(co_hr)) CoUninitialize();
        ExitProcess((UINT)m.wParam);
    }

    if (SUCCEEDED(co_hr)) CoUninitialize();
    ExitProcess(1);
}
