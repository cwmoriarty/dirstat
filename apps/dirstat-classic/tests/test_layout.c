#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <string.h>

#include "../src/layout.h"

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

    /* 4. Sunburst arcs + polar hit-testing */
    DsArc arcs[16];
    int na = ds_layout_sunburst(nodes, 0, 3, 0.01, arcs, 16);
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

    /* 6. Byte formatter */
    char buf[32];
    ds_format_bytes_ascii(0, buf, sizeof(buf));
    assert(strcmp(buf, "0 B") == 0);
    ds_format_bytes_ascii(1536, buf, sizeof(buf));
    assert(strcmp(buf, "1.5 KB") == 0);
    ds_format_bytes_ascii(5ULL * 1024 * 1024 * 1024, buf, sizeof(buf));
    assert(strcmp(buf, "5.0 GB") == 0);

    printf("dirstat-classic layout tests: ALL PASSED\n");
    return 0;
}
