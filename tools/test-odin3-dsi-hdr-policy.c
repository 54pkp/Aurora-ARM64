/* Independent negative policy checks for the HDR experiment only.
 * Compiles against the private header in patched upstream wlroots.
 * No DRM, compositor, sysfs, mount, LUT file or hardware access.
 */
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "odin_hdr_policy.h"

static void exact_mode_policy(void) {
    assert(odin_dsi_mode_ready(1080, 1920, 120000));
    assert(!odin_dsi_mode_ready(1080, 1920, 0));
    assert(!odin_dsi_mode_ready(1080, 1920, -1));
    assert(!odin_dsi_mode_ready(1080, 1920, 60000));
    assert(!odin_dsi_mode_ready(1080, 1920, 90000));
    assert(!odin_dsi_mode_ready(1080, 1920, 119999));
    assert(!odin_dsi_mode_ready(1080, 1920, 120001));
    assert(!odin_dsi_mode_ready(1920, 1080, 120000));
}

static void keep_lut_truth_table(void) {
    /* Index = active:8, explicit request:4, prior bound:2, replacement:1.
     * Inactive always bypasses. An active replacement without a new request
     * must not inherit old DATA; cursor-only changes can preserve a binding.
     */
    static const bool expected[16] = {
        false, false, false, false, false, false, false, false,
        false, false, true, false, true, true, true, true,
    };
    for (unsigned i = 0; i < 16; ++i) {
        assert(odin_keep_lut((i & 8u) != 0, (i & 4u) != 0,
            (i & 2u) != 0, (i & 1u) != 0) == expected[i]);
    }
}

static struct odin_rgb table[ODIN_ENTRIES];
static struct odin_rgb original[ODIN_ENTRIES];
static const uint32_t peak = 46200u * 65537u;

static void fill_fixture(void) {
    memset(table, 0, sizeof(table));
    for (uint32_t i = 0; i < ODIN_1D; ++i) {
        uint32_t v = ((i * 65535u + 128u) / 256u) * 65537u;
        table[i] = (struct odin_rgb){v, v, v, 0};
    }
    for (uint32_t i = 1; i < 17; ++i) {
        uint32_t v = (uint32_t)((uint64_t)peak * i / 16u);
        table[ODIN_1D + i * 307u] = (struct odin_rgb){v, v, v, 0};
    }
    memcpy(original, table, sizeof(table));
}

static void reject_then_reset(void) {
    assert(!odin_valid_tables(table, ODIN_ENTRIES));
    memcpy(table, original, sizeof(table));
    assert(odin_valid_tables(table, ODIN_ENTRIES));
}

static void bad_table_cases(void) {
    fill_fixture();
    assert(ODIN_ENTRIES == 5170);
    assert(sizeof(table) == 82720u);
    assert(odin_valid_tables(table, ODIN_ENTRIES));
    assert(!odin_valid_tables(NULL, ODIN_ENTRIES));
    assert(!odin_valid_tables(table, 0));
    assert(!odin_valid_tables(table, ODIN_ENTRIES - 1));
    assert(!odin_valid_tables(table, ODIN_ENTRIES + 1));

    table[0].reserved = 1u;
    reject_then_reset();
    table[128].b ^= 1u;
    reject_then_reset();
    table[ODIN_1D - 1].g ^= 1u;
    reject_then_reset();
    table[ODIN_1D + 1].r = peak + 1u;
    reject_then_reset();
    table[ODIN_1D + 2].g = peak + 1u;
    reject_then_reset();
    table[ODIN_1D + 3].b = peak + 1u;
    reject_then_reset();
    table[ODIN_1D + 4].reserved = 1u;
    reject_then_reset();
    // Valid range is not sufficient: the diagonal must be neutral and strictly
    // increasing, with exact black and configured model peak endpoints.
    table[ODIN_1D + 307u].r ^= 1u;
    reject_then_reset();
    table[ODIN_1D + 2u * 307u] = table[ODIN_1D + 307u];
    reject_then_reset();
    table[ODIN_1D] = (struct odin_rgb){1u, 1u, 1u, 0};
    reject_then_reset();
    table[ODIN_ENTRIES - 1] = (struct odin_rgb){peak - 1u, peak - 1u, peak - 1u, 0};
    reject_then_reset();

    // This is only a structural validation policy. It does NOT verify correct
    // spectral response, calibration, real DATA readback or active scanout.
    assert(memcmp(table, original, sizeof(table)) == 0);
}

int main(void) {
    exact_mode_policy();
    keep_lut_truth_table();
    bad_table_cases();
    puts("Exact mode, 16 binding states and malformed table policy checks passed (synthetic only)");
    return 0;
}
