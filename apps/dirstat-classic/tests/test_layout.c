#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "../src/layout.h"

static void *test_calloc_wrapper(size_t n) {
    return calloc(1, n ? n : 1);
}

static void *test_fail_alloc(size_t n) {
    (void)n;
    return NULL;
}

static void ascii_to_u16(const char *src, uint16_t *dst, size_t cap) {
    size_t i = 0;
    while (src[i] && i + 1 < cap) {
        dst[i] = (uint16_t)(unsigned char)src[i];
        i++;
    }
    dst[i] = 0;
}

int main(void) {
    /* 1. Pure-C trig & sqrt precision check */
    assert(fabs(ds_sin(0.0)) < 1e-6);
    assert(fabs(ds_sin(DS_PI * 0.5) - 1.0) < 1e-5);
    assert(fabs(ds_cos(0.0) - 1.0) < 1e-5);
    assert(fabs(ds_cos(DS_PI) + 1.0) < 1e-5);
    assert(fabs(ds_sqrt(144.0) - 12.0) < 1e-6);
    assert(fabs(ds_atan2(1.0, 1.0) - DS_PI * 0.25) < 1e-3);

    /* 2. Build a synthetic 4-node tree: root(1000) -> dirA(600 -> fileA1(400), fileA2(200)), fileB(400) */
    DsNode nodes[5];
    memset(nodes, 0, sizeof(nodes));
    nodes[0] = (DsNode){ .parent = -1, .first_child = 1, .next_sibling = -1, .size = 1000, .allocated = 1000, .file_count = 3, .dir_count = 1, .is_dir = 1 };
    nodes[1] = (DsNode){ .parent = 0, .first_child = 3, .next_sibling = 2, .size = 600, .allocated = 600, .file_count = 2, .dir_count = 0, .is_dir = 1 };
    nodes[2] = (DsNode){ .parent = 0, .first_child = -1, .next_sibling = -1, .size = 400, .allocated = 400, .file_count = 0, .dir_count = 0, .is_dir = 0 };
    nodes[3] = (DsNode){ .parent = 1, .first_child = -1, .next_sibling = 4, .size = 400, .allocated = 400, .is_dir = 0 };
    nodes[4] = (DsNode){ .parent = 1, .first_child = -1, .next_sibling = -1, .size = 200, .allocated = 200, .is_dir = 0 };

    /* 3. Squarified treemap layout bounds & coverage */
    int32_t root_children[2] = { 1, 2 };
    DsRect rects[8];
    int nr = ds_layout_treemap(nodes, root_children, 2, 0, 0, 600, 400, rects, 8);
    assert(nr == 2);
    assert(rects[0].x >= 0 && rects[0].y >= 0 && rects[0].w > 0 && rects[0].h > 0);
    assert(rects[0].w + rects[1].w == 600);
    assert(rects[0].h == 400 && rects[1].h == 400);

    /* 4. Sunburst arcs with heap scratch buffer + polar hit-testing */
    DsArc arcs[16];
    DsSunburstFrame *scratch = (DsSunburstFrame *)calloc(256, sizeof(DsSunburstFrame));
    assert(scratch != NULL);
    int na = ds_layout_sunburst_with_scratch(nodes, 0, 3, 0.01, arcs, 16, scratch, 256);
    free(scratch);
    assert(na == 4);
    assert(ds_hit_test_sunburst(arcs, na, 200.0, 200.0, 40.0, 40.0, 3, 200.0, 200.0) == -2);
    /* Right side of ring 1 (3 o'clock = PI/2 rad -> inside node 1 which covers 0..0.6*2PI) */
    int hit = ds_hit_test_sunburst(arcs, na, 200.0, 200.0, 40.0, 40.0, 3, 260.0, 200.0);
    assert(hit >= 0 && arcs[hit].node_idx == 1);

    /* 5. Live node pruning updates parent & root sizes */
    ds_prune_node_live(nodes, 3);
    assert(nodes[3].deleted == 1);
    assert(nodes[1].size == 200);
    assert(nodes[0].size == 600);
    assert(nodes[0].file_count == 2);

    /* 6. Byte & count formatters */
    char buf[32];
    ds_format_bytes_ascii(0, buf, sizeof(buf));
    assert(strcmp(buf, "0 B") == 0);
    ds_format_bytes_ascii(1536, buf, sizeof(buf));
    assert(strcmp(buf, "1.5 KB") == 0);
    ds_format_bytes_ascii(5ULL * 1024 * 1024 * 1024, buf, sizeof(buf));
    assert(strcmp(buf, "5.0 GB") == 0);

    ds_format_u32_ascii(0, buf, sizeof(buf));
    assert(strcmp(buf, "0") == 0);
    ds_format_u32_ascii(999, buf, sizeof(buf));
    assert(strcmp(buf, "999") == 0);
    ds_format_u32_ascii(1234567, buf, sizeof(buf));
    assert(strcmp(buf, "1,234,567") == 0);

    /* 7. NTFS Reparse tag safety (OneDrive Cloud, WOF, Dedup MUST NOT be skipped; links MUST be skipped) */
    assert(ds_should_skip_reparse_tag(0xA000000Cu) == 1); /* IO_REPARSE_TAG_SYMLINK */
    assert(ds_should_skip_reparse_tag(0xA0000003u) == 1); /* IO_REPARSE_TAG_MOUNT_POINT */
    assert(ds_should_skip_reparse_tag(0xA000001Du) == 1); /* IO_REPARSE_TAG_LX_SYMLINK */
    assert(ds_should_skip_reparse_tag(0x8000001Bu) == 1); /* IO_REPARSE_TAG_APPEXECLINK */
    assert(ds_should_skip_reparse_tag(0x9000001Au) == 0); /* IO_REPARSE_TAG_CLOUD */
    assert(ds_should_skip_reparse_tag(0x9000201Au) == 0); /* IO_REPARSE_TAG_CLOUD_2 (OneDrive) */
    assert(ds_should_skip_reparse_tag(0x9000F01Au) == 0); /* IO_REPARSE_TAG_CLOUD_F */
    assert(ds_should_skip_reparse_tag(0x80000017u) == 0); /* IO_REPARSE_TAG_WOF */
    assert(ds_should_skip_reparse_tag(0x80000013u) == 0); /* IO_REPARSE_TAG_DEDUP */

    /* 8. InodeSet dedup + OOM / full-table safety (no infinite loop, no NULL deref) */
    DsInodeSet set = { 0 };
    assert(ds_inodeset_insert(&set, 1, 100, test_fail_alloc, free) == 1);
    assert(set.slots == NULL && set.cap == 0);
    assert(ds_inodeset_insert(&set, 1, 100, test_calloc_wrapper, free) == 1);
    assert(ds_inodeset_insert(&set, 1, 100, test_calloc_wrapper, free) == 0); /* duplicate */
    assert(ds_inodeset_insert(&set, 2, 100, test_calloc_wrapper, free) == 1); /* different volume */
    for (uint64_t i = 0; i < 5000; i++) {
        assert(ds_inodeset_insert(&set, 1, 1000 + i, test_calloc_wrapper, free) == 1);
    }
    assert(ds_inodeset_insert(&set, 1, 1042, test_calloc_wrapper, free) == 0);
    /* Simulate OOM during rehash on a populated table */
    set.len = set.cap;
    assert(ds_inodeset_insert(&set, 1, 999999, test_fail_alloc, free) == 1);
    ds_inodeset_free(&set, free);

    /* 9. Protected Windows root path guard */
    uint16_t pbuf[256];
    const char *protected_cases[] = {
        "",
        "C:\\",
        "C:",
        "\\\\?\\C:\\",
        "C:\\Windows",
        "C:\\WINDOWS\\",
        "D:\\Program Files",
        "C:\\Program Files (x86)",
        "C:\\Users",
        "C:\\System Volume Information",
        "\\\\server\\share",
        "\\\\?\\UNC\\server\\share\\"
    };
    for (size_t i = 0; i < sizeof(protected_cases) / sizeof(protected_cases[0]); i++) {
        ascii_to_u16(protected_cases[i], pbuf, 256);
        assert(ds_is_protected_win_path_u16(pbuf) == 1);
    }
    const char *allowed_cases[] = {
        "C:\\Users\\Alice\\Downloads\\big.iso",
        "C:\\Temp",
        "C:\\Windows\\Temp\\old.log",
        "D:\\Projects\\dirstat",
        "\\\\server\\share\\folder\\file.bin",
        "\\\\?\\UNC\\server\\share\\folder"
    };
    for (size_t i = 0; i < sizeof(allowed_cases) / sizeof(allowed_cases[0]); i++) {
        ascii_to_u16(allowed_cases[i], pbuf, 256);
        assert(ds_is_protected_win_path_u16(pbuf) == 0);
    }

    /* 10. Multiplication overflow helper */
    size_t prod = 0;
    assert(ds_mul_overflow_size((size_t)-1, 2, &prod) == 1);
    assert(ds_mul_overflow_size(1024, 64, &prod) == 0 && prod == 65536);

    /* 11. Drive root detection & WinSxS component detection */
    uint16_t drv = 0;
    ascii_to_u16("C:\\", pbuf, 256);
    assert(ds_is_drive_root_u16(pbuf, &drv) == 1 && drv == 'C');
    ascii_to_u16("d:", pbuf, 256);
    assert(ds_is_drive_root_u16(pbuf, &drv) == 1 && drv == 'D');
    ascii_to_u16("\\\\?\\e:\\", pbuf, 256);
    assert(ds_is_drive_root_u16(pbuf, &drv) == 1 && drv == 'E');
    ascii_to_u16("C:\\Windows", pbuf, 256);
    assert(ds_is_drive_root_u16(pbuf, &drv) == 0);
    ascii_to_u16("\\\\server\\share", pbuf, 256);
    assert(ds_is_drive_root_u16(pbuf, &drv) == 0);

    ascii_to_u16("C:\\Windows\\WinSxS", pbuf, 256);
    assert(ds_path_in_winsxs_u16(pbuf) == 1);
    ascii_to_u16("\\\\?\\C:\\WINDOWS\\winsxs\\amd64_foo", pbuf, 256);
    assert(ds_path_in_winsxs_u16(pbuf) == 1);
    ascii_to_u16("C:\\Windows\\System32", pbuf, 256);
    assert(ds_path_in_winsxs_u16(pbuf) == 0);
    ascii_to_u16("C:\\MyWinSxSBackup\\file.dll", pbuf, 256);
    assert(ds_path_in_winsxs_u16(pbuf) == 0);

    /* 12. Extended-path prefix stripping & path abbreviation */
    uint16_t out16[256];
    uint16_t exp16[256];
    ascii_to_u16("\\\\?\\C:\\Users\\Alice\\file.bin", pbuf, 256);
    ds_strip_extended_prefix_u16(pbuf, out16, 256);
    ascii_to_u16("C:\\Users\\Alice\\file.bin", exp16, 256);
    assert(memcmp(out16, exp16, 24 * sizeof(uint16_t)) == 0);

    ascii_to_u16("\\\\?\\UNC\\nas\\share\\movie.mkv", pbuf, 256);
    ds_strip_extended_prefix_u16(pbuf, out16, 256);
    ascii_to_u16("\\\\nas\\share\\movie.mkv", exp16, 256);
    assert(memcmp(out16, exp16, 22 * sizeof(uint16_t)) == 0);

    ascii_to_u16("C:\\Normal\\Path.txt", pbuf, 256);
    ds_strip_extended_prefix_u16(pbuf, out16, 256);
    assert(memcmp(out16, pbuf, 19 * sizeof(uint16_t)) == 0);

    ascii_to_u16("C:\\Very\\Long\\Directory\\Name\\Here", pbuf, 256);
    ds_abbreviate_path_u16(pbuf, out16, 16);
    ascii_to_u16("...ry\\Name\\Here", exp16, 256);
    assert(memcmp(out16, exp16, 16 * sizeof(uint16_t)) == 0);

    /* 13. Overflow-safe progress & share permille calculations */
    assert(ds_calc_progress_permille(0, 1000) == 0);
    assert(ds_calc_progress_permille(500, 0) == 0);
    assert(ds_calc_progress_permille(250, 1000) == 250);
    assert(ds_calc_progress_permille(999, 1000) == 990);
    assert(ds_calc_progress_permille(5000, 1000) == 990);
    assert(ds_calc_progress_permille(UINT64_MAX / 2, UINT64_MAX) == 500);

    assert(ds_calc_share_permille(0, 1000) == 0);
    assert(ds_calc_share_permille(250, 1000) == 250);
    assert(ds_calc_share_permille(1000, 1000) == 1000);
    assert(ds_calc_share_permille(1500, 1000) == 1000);
    assert(ds_calc_share_permille(UINT64_MAX / 4, UINT64_MAX) == 250);

    /* 14. LiveBranch top-K selection + live treemap/sunburst rendering */
    DsLiveBranch live_b[100];
    memset(live_b, 0, sizeof(live_b));
    for (int i = 0; i < 100; i++) {
        live_b[i].size = (uint64_t)((i * 37) % 100) * 1024ULL;
        live_b[i].allocated = live_b[i].size;
        live_b[i].files = (uint32_t)(i + 1);
        live_b[i].is_dir = (uint8_t)(i % 2);
        live_b[i].color_idx = (uint8_t)(i % 10);
    }
    int top_idx[DS_LIVE_SNAP_MAX];
    int top_n = ds_select_top_live_branches(live_b, 100, top_idx, DS_LIVE_SNAP_MAX);
    assert(top_n == DS_LIVE_SNAP_MAX);
    assert(live_b[top_idx[0]].size == 99ULL * 1024ULL);
    for (int i = 1; i < top_n; i++) {
        assert(live_b[top_idx[i - 1]].size >= live_b[top_idx[i]].size);
    }

    DsLiveBranchSnap snaps[3];
    memset(snaps, 0, sizeof(snaps));
    snaps[0].size = 6000; snaps[0].allocated = 6000; snaps[0].files = 10; snaps[0].is_dir = 1;
    snaps[1].size = 3000; snaps[1].allocated = 3000; snaps[1].files = 5;  snaps[1].is_dir = 1;
    snaps[2].size = 1000; snaps[2].allocated = 1000; snaps[2].files = 1;  snaps[2].is_dir = 0;
    DsNode live_nodes[DS_LIVE_SNAP_MAX + 1];
    int32_t live_children[DS_LIVE_SNAP_MAX];
    int ln = ds_build_live_nodes(snaps, 3, 10000, live_nodes, live_children);
    assert(ln == 3);
    assert(live_nodes[0].size == 10000 && live_nodes[1].size == 6000);
    DsRect live_rects[8];
    int lnr = ds_layout_treemap(live_nodes, live_children, ln, 0, 0, 500, 300, live_rects, 8);
    assert(lnr == 3);
    assert(live_rects[0].node_idx == 1 && live_rects[0].w > 0 && live_rects[0].h > 0);

    DsArc live_arcs[8];
    DsSunburstFrame *sb_scratch2 = (DsSunburstFrame *)calloc(64, sizeof(DsSunburstFrame));
    assert(sb_scratch2 != NULL);
    int lna = ds_layout_sunburst_with_scratch(live_nodes, 0, 1, 0.01, live_arcs, 8, sb_scratch2, 64);
    free(sb_scratch2);
    assert(lna == 3);
    assert(live_arcs[0].node_idx == 1);

    printf("dirstat-classic layout tests: ALL PASSED (14/14 suites)\n");
    return 0;
}
