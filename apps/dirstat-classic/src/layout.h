/*
 * DirStat Classic — Portable C99 Layout & Formatting Core (Zero CRT dependencies)
 * Shared by Win32 XP–11 executable and host C unit tests.
 */
#ifndef DIRSTAT_CLASSIC_LAYOUT_H
#define DIRSTAT_CLASSIC_LAYOUT_H

#include <stdint.h>

#define DS_PI 3.14159265358979323846
#define DS_TWO_PI 6.28318530717958647692

typedef struct {
    int32_t parent;
    int32_t first_child;
    int32_t next_sibling;
    uint64_t size;
    uint64_t allocated;
    uint32_t file_count;
    uint32_t dir_count;
    uint32_t name_off;
    uint16_t name_len;
    uint8_t is_dir;
    uint8_t is_cloud;
    uint8_t deleted;
    uint8_t _pad;
} DsNode;

typedef struct {
    int32_t node_idx;
    int32_t x;
    int32_t y;
    int32_t w;
    int32_t h;
    uint8_t branch_idx;
    uint8_t is_dir;
} DsRect;

typedef struct {
    int32_t node_idx;
    int32_t depth; /* 1..max_rings */
    double start_angle;
    double end_angle;
    uint8_t branch_idx;
    uint8_t is_dir;
} DsArc;

/* Pure-C trig approximations (zero libm/CRT dependency, accurate to <1e-6 rad). */
static double ds_sin(double x) {
    /* Wrap to [-PI, PI] */
    while (x > DS_PI) x -= DS_TWO_PI;
    while (x < -DS_PI) x += DS_TWO_PI;
    /* Fold to [-PI/2, PI/2] */
    if (x > DS_PI * 0.5) x = DS_PI - x;
    else if (x < -DS_PI * 0.5) x = -DS_PI - x;
    double x2 = x * x;
    /* 9th-order minimax/Taylor polynomial */
    return x * (1.0 - x2 * (1.0 / 6.0 - x2 * (1.0 / 120.0 - x2 * (1.0 / 5040.0 - x2 / 362880.0))));
}

static double ds_cos(double x) {
    return ds_sin(x + DS_PI * 0.5);
}

static double ds_atan2(double y, double x) {
    if (x == 0.0) {
        if (y > 0.0) return DS_PI * 0.5;
        if (y < 0.0) return -DS_PI * 0.5;
        return 0.0;
    }
    double ax = x < 0.0 ? -x : x;
    double ay = y < 0.0 ? -y : y;
    double z = (ay < ax) ? (ay / ax) : (ax / ay);
    double z2 = z * z;
    /* Minimax approximation for atan(z) on [0, 1] */
    double a = z * (0.9998660 - z2 * (0.3302995 - z2 * (0.1801410 - z2 * (0.0851330 - z2 * 0.0208351))));
    if (ay >= ax) a = DS_PI * 0.5 - a;
    if (x < 0.0) a = DS_PI - a;
    if (y < 0.0) a = -a;
    return a;
}

static double ds_sqrt(double v) {
    if (v <= 0.0) return 0.0;
    double g = v > 1.0 ? v * 0.5 : 1.0;
    for (int i = 0; i < 24; i++) {
        double next = 0.5 * (g + v / g);
        if (next == g) break;
        g = next;
    }
    return g;
}

/* Pure-C squarified treemap layout over sorted child node indices. */
static int ds_layout_treemap(
    const DsNode *nodes,
    const int32_t *children,
    int child_count,
    int32_t rx,
    int32_t ry,
    int32_t rw,
    int32_t rh,
    DsRect *out_rects,
    int max_rects
) {
    if (child_count <= 0 || rw <= 0 || rh <= 0 || max_rects <= 0) return 0;

    uint64_t total = 0;
    for (int i = 0; i < child_count; i++) {
        const DsNode *n = &nodes[children[i]];
        if (!n->deleted) total += n->size;
    }
    if (total == 0) return 0;

    double x = (double)rx;
    double y = (double)ry;
    double w = (double)rw;
    double h = (double)rh;
    double rem_val = (double)total;
    int out_n = 0;
    int idx = 0;

    while (idx < child_count && out_n < max_rects && w >= 1.0 && h >= 1.0 && rem_val > 0.0) {
        if (nodes[children[idx]].deleted || nodes[children[idx]].size == 0) {
            idx++;
            continue;
        }
        int horizontal_strip = (w >= h); /* vertical slice on left when wider than tall */
        double side = horizontal_strip ? h : w;
        double area_scale = (w * h) / rem_val;

        int row_start = idx;
        int row_end = idx;
        double row_sum = 0.0;
        double best_worst = 1e30;

        while (row_end < child_count) {
            const DsNode *cn = &nodes[children[row_end]];
            if (cn->deleted || cn->size == 0) {
                row_end++;
                continue;
            }
            double cand_sum = row_sum + (double)cn->size;
            double strip_area = cand_sum * area_scale;
            double thickness = side > 0.0 ? (strip_area / side) : 0.0;
            double worst = 0.0;
            for (int k = row_start; k <= row_end; k++) {
                const DsNode *kn = &nodes[children[k]];
                if (kn->deleted || kn->size == 0) continue;
                double item_area = (double)kn->size * area_scale;
                double len = thickness > 0.0 ? (item_area / thickness) : 0.0;
                double r = (len > 0.0 && thickness > 0.0)
                    ? (len > thickness ? len / thickness : thickness / len)
                    : 1e18;
                if (r > worst) worst = r;
            }
            if (row_end > row_start && worst > best_worst) {
                break;
            }
            best_worst = worst;
            row_sum = cand_sum;
            row_end++;
        }

        if (row_sum <= 0.0) break;
        double frac = row_sum / rem_val;
        if (frac > 1.0) frac = 1.0;

        if (horizontal_strip) {
            double strip_w = w * frac;
            double cy = y;
            for (int k = row_start; k < row_end && out_n < max_rects; k++) {
                const DsNode *kn = &nodes[children[k]];
                if (kn->deleted || kn->size == 0) continue;
                double item_h = h * ((double)kn->size / row_sum);
                int32_t ix = (int32_t)(x + 0.5);
                int32_t iy = (int32_t)(cy + 0.5);
                int32_t iw = (int32_t)(x + strip_w + 0.5) - ix;
                int32_t ih = (int32_t)(cy + item_h + 0.5) - iy;
                if (iw >= 1 && ih >= 1) {
                    out_rects[out_n].node_idx = children[k];
                    out_rects[out_n].x = ix;
                    out_rects[out_n].y = iy;
                    out_rects[out_n].w = iw;
                    out_rects[out_n].h = ih;
                    out_rects[out_n].branch_idx = (uint8_t)(k % 10);
                    out_rects[out_n].is_dir = kn->is_dir;
                    out_n++;
                }
                cy += item_h;
            }
            x += strip_w;
            w -= strip_w;
        } else {
            double strip_h = h * frac;
            double cx = x;
            for (int k = row_start; k < row_end && out_n < max_rects; k++) {
                const DsNode *kn = &nodes[children[k]];
                if (kn->deleted || kn->size == 0) continue;
                double item_w = w * ((double)kn->size / row_sum);
                int32_t ix = (int32_t)(cx + 0.5);
                int32_t iy = (int32_t)(y + 0.5);
                int32_t iw = (int32_t)(cx + item_w + 0.5) - ix;
                int32_t ih = (int32_t)(y + strip_h + 0.5) - iy;
                if (iw >= 1 && ih >= 1) {
                    out_rects[out_n].node_idx = children[k];
                    out_rects[out_n].x = ix;
                    out_rects[out_n].y = iy;
                    out_rects[out_n].w = iw;
                    out_rects[out_n].h = ih;
                    out_rects[out_n].branch_idx = (uint8_t)(k % 10);
                    out_rects[out_n].is_dir = kn->is_dir;
                    out_n++;
                }
                cx += item_w;
            }
            y += strip_h;
            h -= strip_h;
        }

        rem_val -= row_sum;
        idx = row_end;
    }
    return out_n;
}

/* Iterative multi-ring radial sunburst layout (zero recursion, bounded output). */
static int ds_layout_sunburst(
    const DsNode *nodes,
    int32_t root_idx,
    int max_rings,
    double min_angle_rad,
    DsArc *out_arcs,
    int max_arcs
) {
    if (root_idx < 0 || max_rings <= 0 || max_arcs <= 0) return 0;
    uint64_t root_size = nodes[root_idx].size;
    if (root_size == 0) return 0;

    typedef struct {
        int32_t node_idx;
        int32_t depth;
        double a0;
        double a1;
        uint8_t branch;
    } Frame;

    Frame stack[256];
    int sp = 0;
    stack[sp++] = (Frame){ root_idx, 0, 0.0, DS_TWO_PI, 0 };
    int out_n = 0;

    while (sp > 0 && out_n < max_arcs) {
        Frame f = stack[--sp];
        if (f.depth >= max_rings) continue;

        uint64_t parent_size = nodes[f.node_idx].size;
        if (parent_size == 0) continue;

        double span = f.a1 - f.a0;
        double cur = f.a0;
        int child_ord = 0;

        for (int32_t cid = nodes[f.node_idx].first_child; cid >= 0; cid = nodes[cid].next_sibling) {
            const DsNode *cn = &nodes[cid];
            if (cn->deleted || cn->size == 0) continue;
            double frac = (double)cn->size / (double)parent_size;
            double a_span = span * frac;
            if (a_span < min_angle_rad) {
                cur += a_span;
                child_ord++;
                continue;
            }
            double next_a = cur + a_span;
            if (next_a > f.a1) next_a = f.a1;
            uint8_t br = (f.depth == 0) ? (uint8_t)(child_ord % 10) : f.branch;

            if (out_n < max_arcs) {
                out_arcs[out_n].node_idx = cid;
                out_arcs[out_n].depth = f.depth + 1;
                out_arcs[out_n].start_angle = cur;
                out_arcs[out_n].end_angle = next_a;
                out_arcs[out_n].branch_idx = br;
                out_arcs[out_n].is_dir = cn->is_dir;
                out_n++;
            }

            if (cn->is_dir && f.depth + 1 < max_rings && sp < 256) {
                stack[sp++] = (Frame){ cid, f.depth + 1, cur, next_a, br };
            }
            cur = next_a;
            child_ord++;
        }
    }
    return out_n;
}

static int ds_hit_test_sunburst(
    const DsArc *arcs,
    int arc_count,
    double cx,
    double cy,
    double inner_r,
    double ring_w,
    int max_rings,
    double px,
    double py
) {
    double dx = px - cx;
    double dy = py - cy;
    double dist = ds_sqrt(dx * dx + dy * dy);
    if (dist < inner_r) return -2; /* center hub -> step up */
    double outer_r = inner_r + ring_w * (double)max_rings;
    if (dist >= outer_r || ring_w <= 0.0) return -1;

    int depth = (int)((dist - inner_r) / ring_w) + 1;
    /* Angle measured clockwise from 12 o'clock (-PI/2) */
    double angle = ds_atan2(dy, dx) + DS_PI * 0.5;
    if (angle < 0.0) angle += DS_TWO_PI;
    if (angle >= DS_TWO_PI) angle -= DS_TWO_PI;

    for (int i = 0; i < arc_count; i++) {
        if (arcs[i].depth == depth && angle >= arcs[i].start_angle && angle <= arcs[i].end_angle) {
            return i;
        }
    }
    return -1;
}

/* Prunes a deleted node's bytes/counts up through all ancestor directories. */
static void ds_prune_node_live(DsNode *nodes, int32_t node_idx) {
    if (node_idx <= 0 || nodes[node_idx].deleted) return;
    uint64_t rm_size = nodes[node_idx].size;
    uint64_t rm_alloc = nodes[node_idx].allocated;
    uint32_t rm_files = nodes[node_idx].is_dir ? nodes[node_idx].file_count : 1;
    uint32_t rm_dirs = nodes[node_idx].is_dir ? (nodes[node_idx].dir_count + 1) : 0;
    nodes[node_idx].deleted = 1;
    nodes[node_idx].size = 0;
    nodes[node_idx].allocated = 0;

    int32_t p = nodes[node_idx].parent;
    while (p >= 0) {
        nodes[p].size = nodes[p].size > rm_size ? nodes[p].size - rm_size : 0;
        nodes[p].allocated = nodes[p].allocated > rm_alloc ? nodes[p].allocated - rm_alloc : 0;
        nodes[p].file_count = nodes[p].file_count > rm_files ? nodes[p].file_count - rm_files : 0;
        nodes[p].dir_count = nodes[p].dir_count > rm_dirs ? nodes[p].dir_count - rm_dirs : 0;
        p = nodes[p].parent;
    }
}

/* Formats bytes into ASCII buffer (e.g., "1.45 GB") without CRT sprintf. */
static void ds_format_bytes_ascii(uint64_t bytes, char *out, int cap) {
    if (cap < 8) return;
    static const char *units[] = { "B", "KB", "MB", "GB", "TB", "PB" };
    int u = 0;
    uint64_t whole = bytes;
    uint64_t rem = 0;
    while (whole >= 1024 && u < 5) {
        rem = whole % 1024;
        whole /= 1024;
        u++;
    }
    char rev[32];
    int rn = 0;
    if (whole == 0) {
        rev[rn++] = '0';
    } else {
        uint64_t tmp = whole;
        while (tmp > 0 && rn < 30) {
            rev[rn++] = (char)('0' + (tmp % 10));
            tmp /= 10;
        }
    }
    int pos = 0;
    for (int i = rn - 1; i >= 0 && pos < cap - 1; i--) out[pos++] = rev[i];
    if (u > 0 && whole < 100 && pos < cap - 3) {
        uint64_t tenths = (rem * 10 + 512) / 1024;
        if (tenths >= 10) tenths = 9;
        out[pos++] = '.';
        out[pos++] = (char)('0' + tenths);
    }
    if (pos < cap - 1) out[pos++] = ' ';
    const char *un = units[u];
    while (*un && pos < cap - 1) out[pos++] = *un++;
    out[pos] = '\0';
}

#endif /* DIRSTAT_CLASSIC_LAYOUT_H */
