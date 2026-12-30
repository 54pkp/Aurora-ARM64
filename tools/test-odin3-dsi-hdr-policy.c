/* Independent negative policy checks for the HDR experiment only.
 * Compiles against the private header in patched upstream wlroots.
 * No DRM, compositor, sysfs, mount, LUT file or hardware access.
 */
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "odin_hdr_policy.h"
#include "odin_native_policy.h"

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


static void native_policy_cases(void) {
    char hash[65];
    odin_sha256("abc", 3, hash);
    assert(!strcmp(hash, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
    odin_sha256("", 0, hash);
    assert(!strcmp(hash, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"));
    const char *long_fixture="abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
    odin_sha256(long_fixture,strlen(long_fixture),hash);
    assert(!strcmp(hash,"248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"));
    for(int p=ODIN_PRIM_UNKNOWN;p<=ODIN_PRIM_2020;p++) {
        for(int tf=ODIN_TF_UNKNOWN;tf<=ODIN_TF_SRGB;tf++) {
            enum odin_native_kind want=ODIN_NATIVE_NONE;
            if(p==ODIN_PRIM_P3 && tf==ODIN_TF_G22)want=ODIN_NATIVE_UNIFORM;
            if(p==ODIN_PRIM_2020 && tf==ODIN_TF_PQ)want=ODIN_NATIVE_PQ;
            if(p==ODIN_PRIM_709 && tf==ODIN_TF_SRGB)want=ODIN_NATIVE_SRGB;
            if(p==ODIN_PRIM_709 && tf==ODIN_TF_G22)want=ODIN_NATIVE_G22_709;
            assert(odin_native_source(true,true,true,true,true,false,p,tf)==want);
            assert(odin_native_source(false,true,true,true,true,false,p,tf)==ODIN_NATIVE_NONE);
            assert(odin_native_source(true,false,true,true,true,false,p,tf)==ODIN_NATIVE_NONE);
        }
    }
    for(int bits=0;bits<32;bits++) {
        bool authorized=bits&1, sole=bits&2, allow=bits&4, defaults=bits&8, conflict=bits&16;
        enum odin_native_kind want=(authorized&&sole&&allow&&defaults&&!conflict)?ODIN_NATIVE_G22_709:ODIN_NATIVE_NONE;
        assert(odin_native_source(authorized,sole,false,allow,defaults,conflict,ODIN_PRIM_UNKNOWN,ODIN_TF_UNKNOWN)==want);
    }
    // Explicit conflicting/unsupported source must not silently take SDR fallback.
    assert(odin_native_source(true,true,true,true,true,false,ODIN_PRIM_2020,ODIN_TF_G22)==ODIN_NATIVE_NONE);
    uint64_t data[2]={0}, bypass[2]={1,0};
    uint32_t blobs[2]={88,99};
    assert(odin_native_unoccupied(0,data,bypass));
    assert(!odin_native_unoccupied(7,data,bypass));
    data[0]=88; data[1]=99; bypass[0]=0;
    assert(!odin_native_unoccupied(0,data,bypass));
    assert(odin_native_owns(7,data,bypass,7,blobs));
    assert(!odin_native_owns(6,data,bypass,7,blobs));
    data[1]=100; assert(!odin_native_owns(7,data,bypass,7,blobs));data[1]=99;
    bypass[1]=1; assert(!odin_native_owns(7,data,bypass,7,blobs));
    static struct odin_rgb fake[ODIN_ENTRIES];
    assert(sizeof(fake)==82720);
    for(int k=ODIN_NATIVE_UNIFORM;k<ODIN_NATIVE_COUNT;k++) {
        assert(strlen(odin_native_digest(k))==64);
        assert((odin_native_file(k) == NULL) == (k == ODIN_NATIVE_G22_SOFT));
        assert(!odin_native_tables(fake,ODIN_ENTRIES,k));
        assert(!odin_native_tables(fake,ODIN_ENTRIES-1,k));
        fake[0].reserved=1;
        assert(!odin_native_tables(fake,ODIN_ENTRIES,k));
        fake[0].reserved=0;
        for(int other=k+1;other<ODIN_NATIVE_COUNT;other++) {
            if (other != ODIN_NATIVE_G22_SOFT) assert(strcmp(odin_native_file(k),odin_native_file(other)));
            assert(strcmp(odin_native_digest(k),odin_native_digest(other)));
        }
    }
    assert(!odin_native_file(ODIN_NATIVE_G22_SOFT)); /* no external override for the managed preset */
    assert(!odin_native_file(ODIN_NATIVE_NONE));
    assert(!odin_native_digest(ODIN_NATIVE_NONE));
}

int main(void) {
    native_policy_cases();
    exact_mode_policy();
    keep_lut_truth_table();
    bad_table_cases();
    puts("Exact mode, 16 binding states and malformed table policy checks passed (synthetic only)");
    return 0;
}
