/* CI-only mapping regression. No DRM device, sockets or compositor session.
 * Exercise actual post-transform mapping. Rotation events are a separate test. */
#ifndef WLR_USE_UNSTABLE
#define WLR_USE_UNSTABLE
#endif
#include <math.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <wayland-server-core.h>
#include <wayland-util.h>
#include <wlr/interfaces/wlr_touch.h>
#include <wlr/types/wlr_cursor.h>
#include <wlr/types/wlr_output_layout.h>
#include <wlr/util/box.h>

#define CHECK(test) do { if (!(test)) { \
    fprintf(stderr, "touch mapping failure at line %d\n", __LINE__); return 1; \
} } while (0)

static bool inside(double local, int extent) {
    return local >= 0 && local < extent &&
        wl_fixed_to_double(wl_fixed_from_double(local)) < extent;
}

int main(int argc, char **argv) {
    if (argc != 2 || (strcmp(argv[1], "baseline") && strcmp(argv[1], "edge"))) {
        return 2;
    }
    bool corrected = !strcmp(argv[1], "edge");
    struct wl_display *display = wl_display_create();
    CHECK(display);
    struct wlr_output_layout *layout = wlr_output_layout_create(display);
    CHECK(layout);
    struct wlr_cursor *cursor = wlr_cursor_create();
    CHECK(cursor);
    wlr_cursor_attach_output_layout(cursor, layout);
    const struct wlr_touch_impl impl = { .name = "synthetic" };
    struct wlr_touch touch;
    wlr_touch_init(&touch, &impl, "synthetic");
    wlr_cursor_attach_input_device(cursor, &touch.base);
    const struct wlr_box boxes[] = {
        { .x = 0, .y = 0, .width = 1920, .height = 1080 },
        { .x = 0, .y = 0, .width = 1536, .height = 864 },
        { .x = -1097, .y = -617, .width = 1097, .height = 617 },
        { .x = 37, .y = -53, .width = 1280, .height = 720 },
        { .x = 0, .y = 0, .width = 1, .height = 1 },
    };
    int checked = 0;
    for (size_t i = 0; i < sizeof(boxes)/sizeof(boxes[0]); ++i) {
        const struct wlr_box *b = &boxes[i];
        const double right = b->x + b->width;
        const double bottom = b->y + b->height;
        double lx, ly;
        wlr_cursor_map_to_region(cursor, b);
        wlr_cursor_absolute_to_layout_coords(cursor, NULL, 1, 1, &lx, &ly);
        CHECK(lx == right && ly == bottom);
        const double ux[] = {0, .5, 1, 1 - 1.0/(1024*b->width),
                             1 - 3.0/(1024*b->width), 1 - .5/b->width};
        const double uy[] = {0, .5, 1, 1 - 1.0/(1024*b->height),
                             1 - 3.0/(1024*b->height), 1 - .5/b->height};
        for (size_t j=0; j<sizeof(ux)/sizeof(ux[0]); ++j) {
            for (size_t k=0; k<sizeof(uy)/sizeof(uy[0]); ++k) {
                wlr_cursor_absolute_to_layout_coords(cursor, &touch.base, ux[j], uy[k], &lx, &ly);
                const double rawx = ux[j] * b->width + b->x;
                const double rawy = uy[k] * b->height + b->y;
                const double expectx = corrected ? fmin(rawx, right - 1.0/256) : rawx;
                const double expecty = corrected ? fmin(rawy, bottom - 1.0/256) : rawy;
                CHECK(fabs(lx - expectx) < 1e-9 && fabs(ly - expecty) < 1e-9);
                if (corrected) {
                    CHECK(wlr_box_contains_point(b, lx, ly));
                    CHECK(inside(lx-b->x, b->width) && inside(ly-b->y, b->height));
                }
                ++checked;
            }
        }
        wlr_cursor_absolute_to_layout_coords(cursor, &touch.base, NAN, 1, &lx, &ly);
        CHECK(lx == cursor->x && ly == bottom);
        wlr_cursor_absolute_to_layout_coords(cursor, &touch.base, 1.25, 1, &lx, &ly);
        CHECK(lx > right && ly == bottom);
    }
    wlr_cursor_map_to_region(cursor, &boxes[0]);
    double start, end, unused;
    wlr_cursor_absolute_to_layout_coords(cursor, &touch.base, .039, .5, &start, &unused);
    wlr_cursor_absolute_to_layout_coords(cursor, &touch.base, .9999989827473957, .5, &end, &unused);
    // Two separate roundings as in seatop_down.c. Never compile this test with fast-math.
    volatile double moved = end - start;
    CHECK(inside(start + moved, 1920) == corrected);
    wlr_cursor_detach_input_device(cursor, &touch.base);
    wlr_touch_finish(&touch);
    wlr_cursor_destroy(cursor);
    wlr_output_layout_destroy(layout);
    wl_display_destroy(display);
    printf("touch mapping %s passed %d coordinate pairs and guard/drag checks\n", argv[1], checked);
    return 0;
}
