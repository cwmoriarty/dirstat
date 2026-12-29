/*
 * DirStat Classic — Portable Win32 Disk Space Analyzer (Windows XP SP3 to Windows 11)
 *
 * Pure Win32 C99 implementation with zero CRT (no UCRT / no MSVCRT / no WebView2),
 * zero Windows Registry writes, automatic \\?\ long-path handling, reparse-point &
 * cloud-placeholder safety, NTFS hardlink dedupe, and interactive GDI Sunburst & Treemap.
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
#include <shellapi.h>
#include <shlobj.h>
#include <shlwapi.h>
#include <stdint.h>

#include "layout.h"

#ifndef FILE_ATTRIBUTE_RECALL_ON_OPEN
#define FILE_ATTRIBUTE_RECALL_ON_OPEN 0x00040000
#endif
#ifndef FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
#define FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS 0x00400000
#endif

/* Compiler intrinsic fallbacks for zero-CRT builds. */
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

static HANDLE g_heap = NULL;
static void *ds_alloc(size_t n) { return HeapAlloc(g_heap, HEAP_ZERO_MEMORY, n ? n : 1); }
static void *ds_realloc(void *p, size_t n) {
    return p ? HeapReAlloc(g_heap, HEAP_ZERO_MEMORY, p, n ? n : 1) : ds_alloc(n);
}
static void ds_free(void *p) { if (p) HeapFree(g_heap, 0, p); }

static size_t wlen(const WCHAR *s) {
    size_t n = 0;
    while (s && s[n]) n++;
    return n;
}

static void wcopy(WCHAR *dst, size_t cap, const WCHAR *src) {
    if (!cap) return;
    size_t i = 0;
    while (src && src[i] && i + 1 < cap) { dst[i] = src[i]; i++; }
    dst[i] = 0;
}

static void wcat(WCHAR *dst, size_t cap, const WCHAR *src) {
    size_t len = wlen(dst);
    if (len < cap) wcopy(dst + len, cap - len, src);
}

static int wicontains(const WCHAR *hay, const WCHAR *needle) {
    size_t nl = wlen(needle);
    if (!nl) return 1;
    for (size_t i = 0; hay[i]; i++) {
        size_t j = 0;
        while (j < nl && hay[i + j]) {
            WCHAR a = hay[i + j];
            WCHAR b = needle[j];
            if (a >= L'A' && a <= L'Z') a += 32;
            if (b >= L'A' && b <= L'Z') b += 32;
            if (a != b) break;
            j++;
        }
        if (j == nl) return 1;
    }
    return 0;
}

static void format_bytes_w(uint64_t bytes, WCHAR *out, int cap) {
    char tmp[32];
    ds_format_bytes_ascii(bytes, tmp, (int)sizeof(tmp));
    int i = 0;
    while (tmp[i] && i + 1 < cap) { out[i] = (WCHAR)(unsigned char)tmp[i]; i++; }
    out[i] = 0;
}

/* Control IDs & custom messages */
#define ID_COMBO_DRIVE   101
#define ID_BTN_BROWSE    102
#define ID_BTN_SCAN      103
#define ID_BTN_VIEW      104
#define ID_BTN_UP        105
#define ID_BTN_THEME     106
#define ID_BTN_REVEAL    107
#define ID_BTN_RECYCLE   108
#define ID_LISTVIEW      109
#define ID_STATUSBAR     110
#define WM_SCAN_PROGRESS (WM_APP + 1)
#define WM_SCAN_DONE     (WM_APP + 2)

/* Arena holding scanned tree */
typedef struct {
    DsNode *nodes;
    int32_t node_count;
    int32_t node_cap;
    WCHAR *names;
    uint32_t name_len;
    uint32_t name_cap;
    WCHAR root_path[1024];
    uint64_t cloud_files;
    uint64_t cloud_bytes;
    uint64_t hardlink_saved;
    uint32_t skipped_dirs;
} ScanArena;

/* Open-addressed hash set for NTFS (vol_serial, file_index) hardlink deduplication */
typedef struct {
    uint64_t key;
    uint32_t vol;
    uint8_t used;
} InodeSlot;

typedef struct {
    InodeSlot *slots;
    uint32_t cap;
    uint32_t len;
} InodeSet;

static void inodeset_free(InodeSet *s) {
    ds_free(s->slots);
    s->slots = NULL; s->cap = 0; s->len = 0;
}

static int inodeset_insert(InodeSet *s, uint32_t vol, uint64_t idx) {
    if (s->len * 2 >= s->cap) {
        uint32_t new_cap = s->cap ? s->cap * 2 : 4096;
        InodeSlot *ns = (InodeSlot *)ds_alloc(sizeof(InodeSlot) * new_cap);
        if (!ns) return 1;
        for (uint32_t i = 0; i < s->cap; i++) {
            if (!s->slots[i].used) continue;
            uint32_t h = (uint32_t)((s->slots[i].key ^ ((uint64_t)s->slots[i].vol << 32)) * 11400714819323198485ULL >> 32) & (new_cap - 1);
            while (ns[h].used) h = (h + 1) & (new_cap - 1);
            ns[h] = s->slots[i];
        }
        ds_free(s->slots);
        s->slots = ns;
        s->cap = new_cap;
    }
    uint32_t mask = s->cap - 1;
    uint32_t h = (uint32_t)((idx ^ ((uint64_t)vol << 32)) * 11400714819323198485ULL >> 32) & mask;
    while (s->slots[h].used) {
        if (s->slots[h].vol == vol && s->slots[h].key == idx) return 0; /* duplicate hardlink */
        h = (h + 1) & mask;
    }
    s->slots[h].vol = vol;
    s->slots[h].key = idx;
    s->slots[h].used = 1;
    s->len++;
    return 1;
}

static void arena_free(ScanArena *a) {
    ds_free(a->nodes);
    ds_free(a->names);
    memset(a, 0, sizeof(*a));
}

static int32_t arena_push_node(ScanArena *a, int32_t parent, const WCHAR *name, uint8_t is_dir) {
    if (a->node_count >= a->node_cap) {
        int32_t next = a->node_cap ? a->node_cap * 2 : 8192;
        DsNode *nn = (DsNode *)ds_realloc(a->nodes, sizeof(DsNode) * (size_t)next);
        if (!nn) return -1;
        a->nodes = nn;
        a->node_cap = next;
    }
    size_t nl = wlen(name);
    if (nl > 65534) nl = 65534;
    if (a->name_len + (uint32_t)nl + 1 > a->name_cap) {
        uint32_t next = a->name_cap ? a->name_cap * 2 : 65536;
        while (next < a->name_len + (uint32_t)nl + 1) next *= 2;
        WCHAR *nm = (WCHAR *)ds_realloc(a->names, sizeof(WCHAR) * (size_t)next);
        if (!nm) return -1;
        a->names = nm;
        a->name_cap = next;
    }
    uint32_t off = a->name_len;
    memcpy(a->names + off, name, (nl + 1) * sizeof(WCHAR));
    a->name_len += (uint32_t)nl + 1;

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

static void build_node_path(const ScanArena *a, int32_t idx, WCHAR *out, size_t cap) {
    if (!a || idx < 0 || idx >= a->node_count) { out[0] = 0; return; }
    int32_t chain[128];
    int depth = 0;
    int32_t cur = idx;
    while (cur > 0 && depth < 128) {
        chain[depth++] = cur;
        cur = a->nodes[cur].parent;
    }
    wcopy(out, cap, a->root_path);
    for (int i = depth - 1; i >= 0; i--) {
        size_t l = wlen(out);
        if (l > 0 && out[l - 1] != L'\\' && out[l - 1] != L'/') wcat(out, cap, L"\\");
        wcat(out, cap, a->names + a->nodes[chain[i]].name_off);
    }
}

/* Prepend \\?\ or \\?\UNC\ for long paths so >260 character paths work on XP..11. */
static void to_extended_path(const WCHAR *in, WCHAR *out, size_t cap) {
    size_t l = wlen(in);
    if (l >= 4 && in[0] == L'\\' && in[1] == L'\\' && in[2] == L'?' && in[3] == L'\\') {
        wcopy(out, cap, in);
        return;
    }
    if (l >= 2 && in[0] == L'\\' && in[1] == L'\\') {
        wcopy(out, cap, L"\\\\?\\UNC\\");
        wcat(out, cap, in + 2);
    } else if (l >= 2 && in[1] == L':') {
        wcopy(out, cap, L"\\\\?\\");
        wcat(out, cap, in);
    } else {
        wcopy(out, cap, in);
    }
}

/* Application State */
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
    HWND listview;
    HWND statusbar;
    HFONT ui_font;
    HFONT bold_font;

    ScanArena arena;
    ScanArena *pending_arena;
    HANDLE scan_thread;
    volatile LONG cancel_flag;
    volatile LONG scan_running;
    volatile LONG progress_files;
    volatile LONG progress_dirs;

    int32_t current_dir;
    int32_t hovered_node;
    int view_mode; /* 0 = Sunburst, 1 = Treemap */
    int dark_mode; /* 1 = Dark, 0 = Light */

    RECT chart_rect;
    DsArc arcs[1024];
    int arc_count;
    DsRect rects[1024];
    int rect_count;
    int32_t list_nodes[2048];
    int list_count;
    double sb_cx, sb_cy, sb_inner_r, sb_ring_w;
} AppState;

static AppState g_app;

/* Signature milkweed.app green first, interleaved high-contrast sibling palette */
static const COLORREF PALETTE_LIGHT[10] = {
    RGB(0x2d, 0x6a, 0x4f), RGB(0x2b, 0x9e, 0xb3), RGB(0xd9, 0xa4, 0x41),
    RGB(0xd4, 0x6b, 0x48), RGB(0x8f, 0x7a, 0xe6), RGB(0x40, 0x91, 0x6c),
    RGB(0xd9, 0x48, 0x85), RGB(0x5a, 0x7d, 0x9a), RGB(0x52, 0xb7, 0x88),
    RGB(0xa6, 0x8a, 0x64)
};

static COLORREF shade_color(COLORREF c, int depth, int dark, int hovered) {
    int r = GetRValue(c), g = GetGValue(c), b = GetBValue(c);
    int delta = dark ? (-(depth - 1) * 14) : ((depth - 1) * 16);
    if (hovered) delta += dark ? 34 : -22;
    r += delta; g += delta; b += delta;
    if (r < 24) r = 24; if (r > 245) r = 245;
    if (g < 24) g = 24; if (g > 245) g = 245;
    if (b < 24) b = 24; if (b > 245) b = 245;
    return RGB(r, g, b);
}

/* Sort each directory's child linked list descending by size (merge sort on singly-linked list). */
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

typedef struct {
    WCHAR root_path[1024];
} ScanJob;

static DWORD WINAPI scan_worker_proc(LPVOID param) {
    ScanJob *job = (ScanJob *)param;
    ScanArena *arena = (ScanArena *)ds_alloc(sizeof(ScanArena));
    if (!arena) { ds_free(job); InterlockedExchange(&g_app.scan_running, 0); return 0; }

    wcopy(arena->root_path, 1024, job->root_path);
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
    arena_push_node(arena, -1, root_label, 1);

    /* Explicit DFS stack of directory node indices (avoids stack overflow on deep trees) */
    int32_t *stack = (int32_t *)ds_alloc(sizeof(int32_t) * 4096);
    int32_t stack_cap = 4096, sp = 0;
    stack[sp++] = 0;

    WCHAR *dir_path = (WCHAR *)ds_alloc(sizeof(WCHAR) * 32768);
    WCHAR *ext_pattern = (WCHAR *)ds_alloc(sizeof(WCHAR) * 32768);
    WCHAR *file_ext = (WCHAR *)ds_alloc(sizeof(WCHAR) * 32768);
    InodeSet seen_inodes = { 0 };
    DWORD last_tick = GetTickCount();

    while (sp > 0 && !g_app.cancel_flag) {
        int32_t cur_idx = stack[--sp];
        build_node_path(arena, cur_idx, dir_path, 32760);
        to_extended_path(dir_path, ext_pattern, 32760);
        size_t el = wlen(ext_pattern);
        if (el > 0 && ext_pattern[el - 1] != L'\\') wcat(ext_pattern, 32760, L"\\");
        wcat(ext_pattern, 32760, L"*");

        WIN32_FIND_DATAW fd;
        HANDLE hFind = FindFirstFileW(ext_pattern, &fd);
        if (hFind == INVALID_HANDLE_VALUE) {
            arena->skipped_dirs++;
            continue;
        }

        do {
            if (g_app.cancel_flag) break;
            if (fd.cFileName[0] == L'.' &&
                (fd.cFileName[1] == 0 || (fd.cFileName[1] == L'.' && fd.cFileName[2] == 0))) {
                continue;
            }
            /* Skip NTFS reparse points / junctions / symlinks (prevent loops & double-counting) */
            if (fd.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) {
                continue;
            }

            if (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) {
                int32_t cid = arena_push_node(arena, cur_idx, fd.cFileName, 1);
                if (cid >= 0) {
                    if (sp >= stack_cap) {
                        stack_cap *= 2;
                        stack = (int32_t *)ds_realloc(stack, sizeof(int32_t) * (size_t)stack_cap);
                    }
                    if (stack) stack[sp++] = cid;
                    InterlockedIncrement(&g_app.progress_dirs);
                }
            } else {
                uint64_t logical = ((uint64_t)fd.nFileSizeHigh << 32) | (uint64_t)fd.nFileSizeLow;
                uint8_t is_cloud = (fd.dwFileAttributes & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_OFFLINE)) ? 1 : 0;
                uint64_t allocated = logical;

                if (is_cloud) {
                    allocated = 0;
                    arena->cloud_files++;
                    arena->cloud_bytes += logical;
                } else {
                    size_t dl = wlen(dir_path);
                    wcopy(file_ext, 32760, dir_path);
                    if (dl > 0 && file_ext[dl - 1] != L'\\') wcat(file_ext, 32760, L"\\");
                    wcat(file_ext, 32760, fd.cFileName);
                    WCHAR tmp_ext[32768];
                    to_extended_path(file_ext, tmp_ext, 32760);

                    if (fd.dwFileAttributes & (FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED)) {
                        DWORD hi = 0;
                        DWORD lo = GetCompressedFileSizeW(tmp_ext, &hi);
                        if (lo != INVALID_FILE_SIZE || GetLastError() == NO_ERROR) {
                            allocated = ((uint64_t)hi << 32) | (uint64_t)lo;
                        }
                    }

                    /* Metadata-only handle (0 desired access = zero cloud download) for NTFS hardlinks */
                    if (logical > 0) {
                        HANDLE hf = CreateFileW(tmp_ext, 0,
                            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                            NULL, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, NULL);
                        if (hf != INVALID_HANDLE_VALUE) {
                            BY_HANDLE_FILE_INFORMATION bi;
                            if (GetFileInformationByHandle(hf, &bi) && bi.nNumberOfLinks > 1) {
                                uint64_t fidx = ((uint64_t)bi.nFileIndexHigh << 32) | (uint64_t)bi.nFileIndexLow;
                                if (!inodeset_insert(&seen_inodes, bi.dwVolumeSerialNumber, fidx)) {
                                    arena->hardlink_saved += logical;
                                    allocated = 0;
                                }
                            }
                            CloseHandle(hf);
                        }
                    }
                }

                int32_t cid = arena_push_node(arena, cur_idx, fd.cFileName, 0);
                if (cid >= 0) {
                    arena->nodes[cid].size = logical;
                    arena->nodes[cid].allocated = allocated;
                    arena->nodes[cid].is_cloud = is_cloud;
                    InterlockedIncrement(&g_app.progress_files);
                }
            }
        } while (FindNextFileW(hFind, &fd));

        FindClose(hFind);

        DWORD now = GetTickCount();
        if (now - last_tick >= 120) {
            last_tick = now;
            PostMessageW(g_app.hwnd, WM_SCAN_PROGRESS, 0, 0);
        }
    }

    /* Bottom-up aggregation (nodes are created parent-before-child -> reverse sweep aggregates O(N)) */
    if (!g_app.cancel_flag) {
        for (int32_t i = arena->node_count - 1; i > 0; i--) {
            int32_t p = arena->nodes[i].parent;
            if (p >= 0) {
                arena->nodes[p].size += arena->nodes[i].size;
                arena->nodes[p].allocated += arena->nodes[i].allocated;
                if (arena->nodes[i].is_dir) {
                    arena->nodes[p].file_count += arena->nodes[i].file_count;
                    arena->nodes[p].dir_count += arena->nodes[i].dir_count + 1;
                } else {
                    arena->nodes[p].file_count += 1;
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

    inodeset_free(&seen_inodes);
    ds_free(file_ext);
    ds_free(ext_pattern);
    ds_free(dir_path);
    ds_free(stack);
    ds_free(job);

    g_app.pending_arena = arena;
    InterlockedExchange(&g_app.scan_running, 0);
    PostMessageW(g_app.hwnd, WM_SCAN_DONE, 0, 0);
    return 0;
}

static void populate_drives(HWND combo) {
    SendMessageW(combo, CB_RESETCONTENT, 0, 0);
    WCHAR drives[512];
    DWORD len = GetLogicalDriveStringsW(511, drives);
    if (len == 0 || len > 511) return;
    WCHAR *p = drives;
    while (*p) {
        UINT dt = GetDriveTypeW(p);
        if (dt == DRIVE_FIXED || dt == DRIVE_REMOVABLE || dt == DRIVE_REMOTE) {
            /* Filter out subst drives (WinDirStat #127) */
            WCHAR dev[3] = { p[0], L':', 0 };
            WCHAR target[512];
            DWORD tl = QueryDosDeviceW(dev, target, 511);
            int is_subst = (tl >= 4 && target[0] == L'\\' && target[1] == L'?' && target[2] == L'?' && target[3] == L'\\');
            if (!is_subst) {
                SendMessageW(combo, CB_ADDSTRING, 0, (LPARAM)p);
            }
        }
        p += wlen(p) + 1;
    }
    SendMessageW(combo, CB_SETCURSEL, 0, 0);
}

static void update_status_text(const WCHAR *msg) {
    SendMessageW(g_app.statusbar, SB_SETTEXTW, 0, (LPARAM)msg);
}

static void refresh_layout_and_list(void) {
    g_app.arc_count = 0;
    g_app.rect_count = 0;
    g_app.list_count = 0;
    ListView_DeleteAllItems(g_app.listview);

    if (g_app.arena.node_count <= 0 || g_app.current_dir < 0 || g_app.current_dir >= g_app.arena.node_count) {
        InvalidateRect(g_app.hwnd, &g_app.chart_rect, FALSE);
        return;
    }

    const DsNode *root = &g_app.arena.nodes[g_app.current_dir];
    int32_t children[2048];
    int child_n = 0;
    for (int32_t cid = root->first_child; cid >= 0 && child_n < 2048; cid = g_app.arena.nodes[cid].next_sibling) {
        if (!g_app.arena.nodes[cid].deleted) children[child_n++] = cid;
    }

    /* Populate ListView */
    for (int i = 0; i < child_n; i++) {
        int32_t cid = children[i];
        const DsNode *cn = &g_app.arena.nodes[cid];
        g_app.list_nodes[g_app.list_count++] = cid;

        WCHAR label[300];
        wcopy(label, 300, cn->is_dir ? L"[DIR] " : L"");
        wcat(label, 300, g_app.arena.names + cn->name_off);
        if (cn->is_cloud) wcat(label, 300, L" (Cloud)");

        LVITEMW it;
        memset(&it, 0, sizeof(it));
        it.mask = LVIF_TEXT;
        it.iItem = i;
        it.pszText = label;
        ListView_InsertItem(g_app.listview, &it);

        WCHAR sbuf[32], abuf[32], pbuf[32];
        format_bytes_w(cn->size, sbuf, 32);
        format_bytes_w(cn->allocated, abuf, 32);
        uint32_t pct10 = root->size > 0 ? (uint32_t)((cn->size * 1000ULL) / root->size) : 0;
        wsprintfW(pbuf, L"%u.%u%%", pct10 / 10, pct10 % 10);

        ListView_SetItemText(g_app.listview, i, 1, sbuf);
        ListView_SetItemText(g_app.listview, i, 2, abuf);
        ListView_SetItemText(g_app.listview, i, 3, pbuf);
    }

    /* Compute active chart layout */
    int cw = g_app.chart_rect.right - g_app.chart_rect.left;
    int ch = g_app.chart_rect.bottom - g_app.chart_rect.top;
    if (g_app.view_mode == 0) {
        g_app.arc_count = ds_layout_sunburst(g_app.arena.nodes, g_app.current_dir, 4, 0.018, g_app.arcs, 1024);
        int side = (cw < ch ? cw : ch) - 24;
        if (side < 80) side = 80;
        g_app.sb_cx = g_app.chart_rect.left + cw * 0.5;
        g_app.sb_cy = g_app.chart_rect.top + ch * 0.5;
        g_app.sb_inner_r = side * 0.14;
        g_app.sb_ring_w = (side * 0.48 - g_app.sb_inner_r) / 4.0;
    } else {
        g_app.rect_count = ds_layout_treemap(
            g_app.arena.nodes, children, child_n,
            g_app.chart_rect.left + 8, g_app.chart_rect.top + 8,
            cw - 16, ch - 16, g_app.rects, 1024
        );
    }

    WCHAR path_buf[1024], size_buf[32], alloc_buf[32], status[1280];
    build_node_path(&g_app.arena, g_app.current_dir, path_buf, 1024);
    format_bytes_w(root->size, size_buf, 32);
    format_bytes_w(root->allocated, alloc_buf, 32);
    wsprintfW(status, L"%s  |  %s logical (%s on disk)  |  %u files",
        path_buf, size_buf, alloc_buf, root->file_count);
    update_status_text(status);
    InvalidateRect(g_app.hwnd, &g_app.chart_rect, FALSE);
}

static void draw_sunburst_gdi(HDC hdc, int ox, int oy, int w, int h) {
    COLORREF bg = g_app.dark_mode ? RGB(0x11, 0x15, 0x19) : RGB(0xf7, 0xf8, 0xfa);
    COLORREF border = g_app.dark_mode ? RGB(0x1b, 0x22, 0x29) : RGB(0xff, 0xff, 0xff);
    COLORREF hub_bg = g_app.dark_mode ? RGB(0x18, 0x1e, 0x24) : RGB(0xff, 0xff, 0xff);
    COLORREF ink = g_app.dark_mode ? RGB(0xec, 0xf2, 0xf8) : RGB(0x14, 0x19, 0x1f);
    COLORREF muted = g_app.dark_mode ? RGB(0x91, 0x9c, 0xa8) : RGB(0x57, 0x60, 0x6a);

    RECT full = { 0, 0, w, h };
    HBRUSH b_bg = CreateSolidBrush(bg);
    FillRect(hdc, &full, b_bg);
    DeleteObject(b_bg);

    if (g_app.arena.node_count <= 0) {
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, muted);
        SelectObject(hdc, g_app.ui_font);
        DrawTextW(hdc, L"Select a drive or folder above and click Scan.", -1, &full, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        return;
    }

    double cx = g_app.sb_cx - ox;
    double cy = g_app.sb_cy - oy;
    HPEN pen = CreatePen(PS_SOLID, 1, border);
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

        COLORREF base = PALETTE_LIGHT[a->branch_idx % 10];
        COLORREF fill = shade_color(base, a->depth, g_app.dark_mode, a->node_idx == g_app.hovered_node);
        HBRUSH br = CreateSolidBrush(fill);
        HBRUSH old_br = (HBRUSH)SelectObject(hdc, br);
        Polygon(hdc, pts, pn);
        SelectObject(hdc, old_br);
        DeleteObject(br);
    }

    /* Center hub */
    int ir = (int)g_app.sb_inner_r - 1;
    HPEN hub_pen = CreatePen(PS_SOLID, 2, g_app.dark_mode ? RGB(0x74, 0xc6, 0x9d) : RGB(0x2d, 0x6a, 0x4f));
    SelectObject(hdc, hub_pen);
    HBRUSH hub_br = CreateSolidBrush(hub_bg);
    HBRUSH old_br = (HBRUSH)SelectObject(hdc, hub_br);
    Ellipse(hdc, (int)cx - ir, (int)cy - ir, (int)cx + ir, (int)cy + ir);
    SelectObject(hdc, old_br);
    DeleteObject(hub_br);
    SelectObject(hdc, old_pen);
    DeleteObject(pen);
    DeleteObject(hub_pen);

    int32_t show_idx = (g_app.hovered_node >= 0 && g_app.hovered_node < g_app.arena.node_count)
        ? g_app.hovered_node : g_app.current_dir;
    const DsNode *sn = &g_app.arena.nodes[show_idx];
    WCHAR sz[32];
    format_bytes_w(sn->size, sz, 32);

    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, ink);
    SelectObject(hdc, g_app.bold_font);
    RECT tr1 = { (LONG)(cx - ir + 6), (LONG)(cy - 18), (LONG)(cx + ir - 6), (LONG)(cy + 2) };
    DrawTextW(hdc, sz, -1, &tr1, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

    SetTextColor(hdc, muted);
    SelectObject(hdc, g_app.ui_font);
    RECT tr2 = { (LONG)(cx - ir + 8), (LONG)(cy + 2), (LONG)(cx + ir - 8), (LONG)(cy + 22) };
    DrawTextW(hdc, g_app.arena.names + sn->name_off, -1, &tr2, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
}

static void draw_treemap_gdi(HDC hdc, int ox, int oy, int w, int h) {
    COLORREF bg = g_app.dark_mode ? RGB(0x11, 0x15, 0x19) : RGB(0xf7, 0xf8, 0xfa);
    COLORREF border = g_app.dark_mode ? RGB(0x1b, 0x22, 0x29) : RGB(0xff, 0xff, 0xff);
    RECT full = { 0, 0, w, h };
    HBRUSH b_bg = CreateSolidBrush(bg);
    FillRect(hdc, &full, b_bg);
    DeleteObject(b_bg);

    HPEN pen = CreatePen(PS_SOLID, 1, border);
    HPEN old_pen = (HPEN)SelectObject(hdc, pen);
    SetBkMode(hdc, TRANSPARENT);
    SelectObject(hdc, g_app.ui_font);

    for (int i = 0; i < g_app.rect_count; i++) {
        const DsRect *r = &g_app.rects[i];
        int rx = r->x - ox, ry = r->y - oy;
        COLORREF fill = shade_color(PALETTE_LIGHT[r->branch_idx % 10], 1, g_app.dark_mode, r->node_idx == g_app.hovered_node);
        HBRUSH br = CreateSolidBrush(fill);
        HBRUSH old_br = (HBRUSH)SelectObject(hdc, br);
        Rectangle(hdc, rx, ry, rx + r->w, ry + r->h);
        SelectObject(hdc, old_br);
        DeleteObject(br);

        if (r->w >= 64 && r->h >= 24) {
            SetTextColor(hdc, RGB(0xff, 0xff, 0xff));
            RECT lr = { rx + 4, ry + 3, rx + r->w - 4, ry + r->h - 3 };
            DrawTextW(hdc, g_app.arena.names + g_app.arena.nodes[r->node_idx].name_off, -1, &lr, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
    }
    SelectObject(hdc, old_pen);
    DeleteObject(pen);
}

static void apply_dwm_dark_titlebar(HWND hwnd, BOOL dark) {
    /* Optional dynamic lookup so Windows XP (which has no dwmapi.dll) loads cleanly. */
    HMODULE dwm = LoadLibraryW(L"dwmapi.dll");
    if (!dwm) return;
    typedef HRESULT (WINAPI *DwmSetAttrFn)(HWND, DWORD, LPCVOID, DWORD);
    DwmSetAttrFn fn = (DwmSetAttrFn)(void *)GetProcAddress(dwm, "DwmSetWindowAttribute");
    if (fn) {
        fn(hwnd, 20 /* DWMWA_USE_IMMERSIVE_DARK_MODE */, &dark, sizeof(dark));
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
    int top_h = 36;
    int status_h = 24;
    MoveWindow(g_app.combo_drive, 8, 6, 120, 220, TRUE);
    MoveWindow(g_app.btn_browse, 134, 6, 72, 24, TRUE);
    MoveWindow(g_app.btn_scan, 212, 6, 68, 24, TRUE);
    MoveWindow(g_app.btn_view, 286, 6, 78, 24, TRUE);
    MoveWindow(g_app.btn_up, 370, 6, 52, 24, TRUE);
    MoveWindow(g_app.btn_theme, 428, 6, 56, 24, TRUE);
    MoveWindow(g_app.btn_reveal, 490, 6, 66, 24, TRUE);
    MoveWindow(g_app.btn_recycle, 562, 6, 76, 24, TRUE);

    int body_h = h - top_h - status_h;
    if (body_h < 100) body_h = 100;
    int split_x = (w * 54) / 100;
    if (split_x < 240) split_x = 240;

    g_app.chart_rect.left = 8;
    g_app.chart_rect.top = top_h + 4;
    g_app.chart_rect.right = split_x - 4;
    g_app.chart_rect.bottom = top_h + body_h - 4;

    MoveWindow(g_app.listview, split_x + 4, top_h + 4, w - split_x - 12, body_h - 8, TRUE);
    SendMessageW(g_app.statusbar, WM_SIZE, 0, 0);
    refresh_layout_and_list();
}

static void start_scan_path(const WCHAR *path) {
    if (g_app.scan_running) {
        InterlockedExchange(&g_app.cancel_flag, 1);
        return;
    }
    if (!path || !path[0]) return;
    ScanJob *job = (ScanJob *)ds_alloc(sizeof(ScanJob));
    if (!job) return;
    wcopy(job->root_path, 1024, path);
    InterlockedExchange(&g_app.cancel_flag, 0);
    InterlockedExchange(&g_app.progress_files, 0);
    InterlockedExchange(&g_app.progress_dirs, 0);
    InterlockedExchange(&g_app.scan_running, 1);
    SetWindowTextW(g_app.btn_scan, L"Stop");
    update_status_text(L"Scanning...");
    g_app.scan_thread = CreateThread(NULL, 0, scan_worker_proc, job, 0, NULL);
}

static int32_t get_selected_list_node(void) {
    int sel = ListView_GetNextItem(g_app.listview, -1, LVNI_SELECTED);
    if (sel < 0 || sel >= g_app.list_count) return -1;
    return g_app.list_nodes[sel];
}

static void reveal_selected(void) {
    int32_t nid = get_selected_list_node();
    if (nid < 0) return;
    WCHAR path[1024], arg[1100];
    build_node_path(&g_app.arena, nid, path, 1024);
    wcopy(arg, 1100, L"/select,\"");
    wcat(arg, 1100, path);
    wcat(arg, 1100, L"\"");
    ShellExecuteW(g_app.hwnd, L"open", L"explorer.exe", arg, NULL, SW_SHOWNORMAL);
}

static void recycle_selected(void) {
    int32_t nid = get_selected_list_node();
    if (nid <= 0) return;
    WCHAR path[1024];
    build_node_path(&g_app.arena, nid, path, 1024);

    if (wicontains(path, L"\\onedrive") || wicontains(path, L"\\dropbox") ||
        wicontains(path, L"\\google drive") || wicontains(path, L"\\iclouddrive")) {
        int ans = MessageBoxW(
            g_app.hwnd,
            L"This item is inside a cloud-synced folder. Moving it to the Recycle Bin may also delete synced cloud copies.\n\nContinue?",
            L"Cloud-Synced Folder Warning",
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2
        );
        if (ans != IDYES) return;
    }

    WCHAR dbl_nul[1028];
    memset(dbl_nul, 0, sizeof(dbl_nul));
    wcopy(dbl_nul, 1024, path);

    SHFILEOPSTRUCTW op;
    memset(&op, 0, sizeof(op));
    op.hwnd = g_app.hwnd;
    op.wFunc = FO_DELETE;
    op.pFrom = dbl_nul;
    op.fFlags = FOF_ALLOWUNDO;
    if (SHFileOperationW(&op) == 0 && !op.fAnyOperationsAborted) {
        ds_prune_node_live(g_app.arena.nodes, nid);
        g_app.hovered_node = -1;
        refresh_layout_and_list();
    }
}

static int32_t hit_test_chart(int mx, int my) {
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

static LRESULT CALLBACK main_wnd_proc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    switch (msg) {
    case WM_CREATE: {
        g_app.hwnd = hwnd;
        g_app.ui_font = CreateFontW(-13, 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");
        g_app.bold_font = CreateFontW(-14, 0, 0, 0, FW_SEMIBOLD, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");

        g_app.combo_drive = CreateWindowExW(0, L"COMBOBOX", NULL, WS_CHILD | WS_VISIBLE | CBS_DROPDOWN | CBS_AUTOHSCROLL, 0, 0, 0, 0, hwnd, (HMENU)ID_COMBO_DRIVE, NULL, NULL);
        g_app.btn_browse  = CreateWindowExW(0, L"BUTTON", L"Browse...", WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON, 0, 0, 0, 0, hwnd, (HMENU)ID_BTN_BROWSE, NULL, NULL);
        g_app.btn_scan    = CreateWindowExW(0, L"BUTTON", L"Scan", WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON, 0, 0, 0, 0, hwnd, (HMENU)ID_BTN_SCAN, NULL, NULL);
        g_app.btn_view    = CreateWindowExW(0, L"BUTTON", L"Treemap", WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON, 0, 0, 0, 0, hwnd, (HMENU)ID_BTN_VIEW, NULL, NULL);
        g_app.btn_up      = CreateWindowExW(0, L"BUTTON", L"Up", WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON, 0, 0, 0, 0, hwnd, (HMENU)ID_BTN_UP, NULL, NULL);
        g_app.btn_theme   = CreateWindowExW(0, L"BUTTON", L"Light", WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON, 0, 0, 0, 0, hwnd, (HMENU)ID_BTN_THEME, NULL, NULL);
        g_app.btn_reveal  = CreateWindowExW(0, L"BUTTON", L"Reveal", WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON, 0, 0, 0, 0, hwnd, (HMENU)ID_BTN_REVEAL, NULL, NULL);
        g_app.btn_recycle = CreateWindowExW(0, L"BUTTON", L"Recycle", WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON, 0, 0, 0, 0, hwnd, (HMENU)ID_BTN_RECYCLE, NULL, NULL);

        g_app.listview = CreateWindowExW(WS_EX_CLIENTEDGE, WC_LISTVIEWW, NULL,
            WS_CHILD | WS_VISIBLE | LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS,
            0, 0, 0, 0, hwnd, (HMENU)ID_LISTVIEW, NULL, NULL);
        ListView_SetExtendedListViewStyle(g_app.listview, LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER);

        LVCOLUMNW col;
        memset(&col, 0, sizeof(col));
        col.mask = LVCF_TEXT | LVCF_WIDTH | LVCF_FMT;
        col.fmt = LVCFMT_LEFT;  col.cx = 210; col.pszText = (LPWSTR)L"Name";      ListView_InsertColumn(g_app.listview, 0, &col);
        col.fmt = LVCFMT_RIGHT; col.cx = 86;  col.pszText = (LPWSTR)L"Size";      ListView_InsertColumn(g_app.listview, 1, &col);
        col.fmt = LVCFMT_RIGHT; col.cx = 86;  col.pszText = (LPWSTR)L"On Disk";   ListView_InsertColumn(g_app.listview, 2, &col);
        col.fmt = LVCFMT_RIGHT; col.cx = 62;  col.pszText = (LPWSTR)L"Share";     ListView_InsertColumn(g_app.listview, 3, &col);

        g_app.statusbar = CreateWindowExW(0, STATUSCLASSNAMEW, L"DirStat Classic (Win32 XP-11) — Ready",
            WS_CHILD | WS_VISIBLE | SBARS_SIZEGRIP, 0, 0, 0, 0, hwnd, (HMENU)ID_STATUSBAR, NULL, NULL);

        HWND ctrls[] = { g_app.combo_drive, g_app.btn_browse, g_app.btn_scan, g_app.btn_view, g_app.btn_up, g_app.btn_theme, g_app.btn_reveal, g_app.btn_recycle, g_app.listview };
        for (int i = 0; i < (int)(sizeof(ctrls) / sizeof(ctrls[0])); i++) {
            SendMessageW(ctrls[i], WM_SETFONT, (WPARAM)g_app.ui_font, TRUE);
        }

        g_app.dark_mode = 1;
        g_app.hovered_node = -1;
        populate_drives(g_app.combo_drive);
        apply_theme_to_controls();
        return 0;
    }

    case WM_SIZE:
        layout_controls(LOWORD(lp), HIWORD(lp));
        return 0;

    case WM_COMMAND:
        switch (LOWORD(wp)) {
        case ID_BTN_BROWSE: {
            BROWSEINFOW bi;
            memset(&bi, 0, sizeof(bi));
            bi.hwndOwner = hwnd;
            bi.lpszTitle = L"Choose a folder to scan";
            bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
            LPITEMIDLIST pidl = SHBrowseForFolderW(&bi);
            if (pidl) {
                WCHAR chosen[1024];
                if (SHGetPathFromIDListW(pidl, chosen)) {
                    SetWindowTextW(g_app.combo_drive, chosen);
                    start_scan_path(chosen);
                }
                CoTaskMemFree(pidl);
            }
            return 0;
        }
        case ID_BTN_SCAN: {
            WCHAR target[1024];
            GetWindowTextW(g_app.combo_drive, target, 1024);
            start_scan_path(target);
            return 0;
        }
        case ID_BTN_VIEW:
            g_app.view_mode = 1 - g_app.view_mode;
            SetWindowTextW(g_app.btn_view, g_app.view_mode == 0 ? L"Treemap" : L"Sunburst");
            refresh_layout_and_list();
            return 0;
        case ID_BTN_UP:
            if (g_app.arena.node_count > 0 && g_app.current_dir > 0) {
                g_app.current_dir = g_app.arena.nodes[g_app.current_dir].parent;
                if (g_app.current_dir < 0) g_app.current_dir = 0;
                g_app.hovered_node = -1;
                refresh_layout_and_list();
            }
            return 0;
        case ID_BTN_THEME:
            g_app.dark_mode = 1 - g_app.dark_mode;
            apply_theme_to_controls();
            return 0;
        case ID_BTN_REVEAL:
            reveal_selected();
            return 0;
        case ID_BTN_RECYCLE:
            recycle_selected();
            return 0;
        }
        break;

    case WM_NOTIFY: {
        NMHDR *hdr = (NMHDR *)lp;
        if (hdr->idFrom == ID_LISTVIEW && hdr->code == NM_DBLCLK) {
            int32_t nid = get_selected_list_node();
            if (nid >= 0 && g_app.arena.nodes[nid].is_dir) {
                g_app.current_dir = nid;
                g_app.hovered_node = -1;
                refresh_layout_and_list();
            }
            return 0;
        }
        break;
    }

    case WM_KEYDOWN:
        if (wp == VK_BACK && g_app.current_dir > 0) {
            g_app.current_dir = g_app.arena.nodes[g_app.current_dir].parent;
            if (g_app.current_dir < 0) g_app.current_dir = 0;
            g_app.hovered_node = -1;
            refresh_layout_and_list();
            return 0;
        }
        break;

    case WM_MOUSEMOVE: {
        int mx = (int)(short)LOWORD(lp);
        int my = (int)(short)HIWORD(lp);
        int32_t hit = hit_test_chart(mx, my);
        int32_t next_hover = (hit >= 0) ? hit : -1;
        if (next_hover != g_app.hovered_node) {
            g_app.hovered_node = next_hover;
            InvalidateRect(hwnd, &g_app.chart_rect, FALSE);
            if (next_hover >= 0) {
                WCHAR pbuf[1024], sbuf[32], abuf[32], msg_buf[1200];
                build_node_path(&g_app.arena, next_hover, pbuf, 1024);
                format_bytes_w(g_app.arena.nodes[next_hover].size, sbuf, 32);
                format_bytes_w(g_app.arena.nodes[next_hover].allocated, abuf, 32);
                wsprintfW(msg_buf, L"%s  —  %s (%s on disk)", pbuf, sbuf, abuf);
                update_status_text(msg_buf);
            }
        }
        return 0;
    }

    case WM_LBUTTONUP: {
        int mx = (int)(short)LOWORD(lp);
        int my = (int)(short)HIWORD(lp);
        int32_t hit = hit_test_chart(mx, my);
        if (hit == -2 && g_app.current_dir > 0) {
            g_app.current_dir = g_app.arena.nodes[g_app.current_dir].parent;
            if (g_app.current_dir < 0) g_app.current_dir = 0;
            g_app.hovered_node = -1;
            refresh_layout_and_list();
        } else if (hit >= 0 && g_app.arena.nodes[hit].is_dir) {
            g_app.current_dir = hit;
            g_app.hovered_node = -1;
            refresh_layout_and_list();
        }
        return 0;
    }

    case WM_SCAN_PROGRESS: {
        WCHAR buf[256];
        wsprintfW(buf, L"Scanning... %ld files in %ld folders", (long)g_app.progress_files, (long)g_app.progress_dirs);
        update_status_text(buf);
        return 0;
    }

    case WM_SCAN_DONE: {
        if (g_app.scan_thread) { CloseHandle(g_app.scan_thread); g_app.scan_thread = NULL; }
        SetWindowTextW(g_app.btn_scan, L"Scan");
        if (g_app.pending_arena) {
            arena_free(&g_app.arena);
            g_app.arena = *g_app.pending_arena;
            ds_free(g_app.pending_arena);
            g_app.pending_arena = NULL;
            g_app.current_dir = 0;
            g_app.hovered_node = -1;
            refresh_layout_and_list();
        } else {
            update_status_text(L"Scan cancelled.");
        }
        return 0;
    }

    case WM_PAINT: {
        PAINTSTRUCT ps;
        HDC hdc = BeginPaint(hwnd, &ps);
        RECT cr;
        GetClientRect(hwnd, &cr);
        HBRUSH wbg = CreateSolidBrush(g_app.dark_mode ? RGB(0x16, 0x1b, 0x22) : RGB(0xf2, 0xf4, 0xf7));
        FillRect(hdc, &cr, wbg);
        DeleteObject(wbg);

        int cw = g_app.chart_rect.right - g_app.chart_rect.left;
        int ch = g_app.chart_rect.bottom - g_app.chart_rect.top;
        if (cw > 0 && ch > 0) {
            HDC mem = CreateCompatibleDC(hdc);
            HBITMAP bmp = CreateCompatibleBitmap(hdc, cw, ch);
            HBITMAP old_bmp = (HBITMAP)SelectObject(mem, bmp);
            if (g_app.view_mode == 0) {
                draw_sunburst_gdi(mem, g_app.chart_rect.left, g_app.chart_rect.top, cw, ch);
            } else {
                draw_treemap_gdi(mem, g_app.chart_rect.left, g_app.chart_rect.top, cw, ch);
            }
            BitBlt(hdc, g_app.chart_rect.left, g_app.chart_rect.top, cw, ch, mem, 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            DeleteObject(bmp);
            DeleteDC(mem);
        }
        EndPaint(hwnd, &ps);
        return 0;
    }

    case WM_DESTROY:
        InterlockedExchange(&g_app.cancel_flag, 1);
        if (g_app.scan_thread) {
            WaitForSingleObject(g_app.scan_thread, 2000);
            CloseHandle(g_app.scan_thread);
        }
        arena_free(&g_app.arena);
        if (g_app.ui_font) DeleteObject(g_app.ui_font);
        if (g_app.bold_font) DeleteObject(g_app.bold_font);
        PostQuitMessage(0);
        return 0;
    }
    return DefWindowProcW(hwnd, msg, wp, lp);
}

void __stdcall WinMainCRTStartup(void) {
    g_heap = GetProcessHeap();
    HINSTANCE hInst = GetModuleHandleW(NULL);

    INITCOMMONCONTROLSEX icc = { sizeof(icc), ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES };
    InitCommonControlsEx(&icc);

    WNDCLASSW wc;
    memset(&wc, 0, sizeof(wc));
    wc.style = CS_HREDRAW | CS_VREDRAW;
    wc.lpfnWndProc = main_wnd_proc;
    wc.hInstance = hInst;
    wc.hCursor = LoadCursorW(NULL, IDC_ARROW);
    wc.hIcon = LoadIconW(NULL, IDI_APPLICATION);
    wc.lpszClassName = L"DirStatClassicWnd";
    RegisterClassW(&wc);

    HWND hwnd = CreateWindowExW(
        0, L"DirStatClassicWnd", L"DirStat — Windows Storage Analyzer (XP–11)",
        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
        CW_USEDEFAULT, CW_USEDEFAULT, 1080, 720,
        NULL, NULL, hInst, NULL
    );

    ShowWindow(hwnd, SW_SHOWDEFAULT);
    UpdateWindow(hwnd);

    MSG m;
    while (GetMessageW(&m, NULL, 0, 0) > 0) {
        TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    ExitProcess((UINT)m.wParam);
}
