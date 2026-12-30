/* Isolated ARM64 CI geometry regression. Link the actual private wlroots
 * shared library. No compositor/backend/output/seat or device is created.
 * Restore here means the public geometry identity box, not a commit/present
 * receipt. Rotation uses wlroots' own transform helpers after projection. */
#ifndef WLR_USE_UNSTABLE
#define WLR_USE_UNSTABLE
#endif
#include <float.h>
#include <limits.h>
#include <math.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <wlr/types/wlr_scene.h>
#include <wlr/util/box.h>
#include <wlr/util/transform.h>

static unsigned checks;
#define CHECK(test) do { \
	++checks; \
	if (!(test)) { \
		fprintf(stderr, "underscan native failure %s:%d: %s\n", __func__, __LINE__, #test); \
		exit(EXIT_FAILURE); \
	} \
} while (0)

typedef bool (*map_point)(const struct wlr_box *, int, int, double, double, double *, double *);

/* Tight absolute/representational tolerance, also at INT_MAX/4 limits.
 * This compares returned results, not a reimplementation of the affine map. */
static bool near(double actual, double expected) {
	return isfinite(actual) &&
		fabs(actual - expected) <= 1e-9 + 32.0 * DBL_EPSILON * fabs(expected);
}

static void expect_rejected(map_point map, const struct wlr_box *inner,
		int width, int height, double x, double y) {
	double out_x = -12345.0, out_y = 98765.0;
	CHECK(!map(inner, width, height, x, y, &out_x, &out_y));
	CHECK(out_x == -12345.0 && out_y == 98765.0);
}

static void expect_anchor(const struct wlr_box *inner, int width, int height,
		double x, double y, double expected_x, double expected_y) {
	double forward_x = NAN, forward_y = NAN, inverse_x = NAN, inverse_y = NAN;
	CHECK(wlr_scene_underscan_validate(inner, width, height));
	CHECK(wlr_scene_underscan_forward(inner, width, height, x, y, &forward_x, &forward_y));
	CHECK(near(forward_x, expected_x) && near(forward_y, expected_y));
	CHECK(wlr_scene_underscan_inverse(inner, width, height,
		expected_x, expected_y, &inverse_x, &inverse_y));
	CHECK(near(inverse_x, x) && near(inverse_y, y));
}

static void roundtrip_and_edges(const struct wlr_box *inner, int width, int height) {
	CHECK(wlr_scene_underscan_validate(inner, width, height));
	const double xs[] = {0, .25, width / 4.0, width / 2.0, nextafter(width, -INFINITY)};
	const double ys[] = {0, .25, height / 4.0, height / 2.0, nextafter(height, -INFINITY)};
	const double left = inner->x, top = inner->y;
	const double right = inner->x + inner->width, bottom = inner->y + inner->height;
	for (size_t i = 0; i < sizeof(xs) / sizeof(xs[0]); ++i) {
		for (size_t j = 0; j < sizeof(ys) / sizeof(ys[0]); ++j) {
			double px = NAN, py = NAN, rx = NAN, ry = NAN;
			CHECK(wlr_scene_underscan_forward(inner, width, height, xs[i], ys[j], &px, &py));
			CHECK(px >= left && px < right && py >= top && py < bottom);
			CHECK(wlr_scene_underscan_inverse(inner, width, height, px, py, &rx, &ry));
			CHECK(rx >= 0 && rx < width && ry >= 0 && ry < height);
			CHECK(near(rx, xs[i]) && near(ry, ys[j]));
		}
	}
	/* Exact half-open endpoints, including immediately preceding subpixels. */
	expect_rejected(wlr_scene_underscan_forward, inner, width, height, nextafter(0.0, -INFINITY), 0);
	expect_rejected(wlr_scene_underscan_forward, inner, width, height, width, 0);
	expect_rejected(wlr_scene_underscan_forward, inner, width, height, 0, nextafter(0.0, -INFINITY));
	expect_rejected(wlr_scene_underscan_forward, inner, width, height, 0, height);
	expect_rejected(wlr_scene_underscan_inverse, inner, width, height, nextafter(left, -INFINITY), top);
	expect_rejected(wlr_scene_underscan_inverse, inner, width, height, right, top);
	expect_rejected(wlr_scene_underscan_inverse, inner, width, height, left, nextafter(top, -INFINITY));
	expect_rejected(wlr_scene_underscan_inverse, inner, width, height, left, bottom);
	double rx = NAN, ry = NAN;
	CHECK(wlr_scene_underscan_inverse(inner, width, height,
		nextafter(right, -INFINITY), nextafter(bottom, -INFINITY), &rx, &ry));
	CHECK(rx >= 0 && rx < width && ry >= 0 && ry < height);
}

static void invalid_inputs(void) {
	const struct wlr_box valid = {.x = 10, .y = 5, .width = 80, .height = 40};
	const int limit = INT_MAX / 4;
	const struct {
		struct wlr_box inner;
		int width, height;
	} invalid[] = {
		{{0, 0, 0, 50}, 100, 50}, {{0, 0, 100, 0}, 100, 50},
		{{0, 0, -1, 50}, 100, 50}, {{0, 0, 101, 50}, 100, 50},
		{{-1, 5, 80, 40}, 100, 50}, {{11, 5, 80, 40}, 100, 50},
		{{10, 6, 80, 40}, 100, 50}, {{10, 1, 80, 48}, 100, 50},
		{{0, 0, 1, 1}, 0, 1}, {{0, 0, 1, 1}, 1, 0},
		{{0, 0, 1, 1}, -1, 1}, {{0, 0, 1, 1}, 1, -1},
		{{0, 0, limit + 1, 1}, limit + 1, 1},
		{{0, 0, 1, limit + 1}, 1, limit + 1},
	};
	CHECK(wlr_scene_underscan_validate(&valid, 100, 50));
	CHECK(!wlr_scene_underscan_validate(NULL, 100, 50));
	expect_rejected(wlr_scene_underscan_forward, NULL, 100, 50, 0, 0);
	expect_rejected(wlr_scene_underscan_inverse, NULL, 100, 50, 10, 5);
	for (size_t i = 0; i < sizeof(invalid) / sizeof(invalid[0]); ++i) {
		const struct wlr_box *b = &invalid[i].inner;
		CHECK(!wlr_scene_underscan_validate(b, invalid[i].width, invalid[i].height));
		expect_rejected(wlr_scene_underscan_forward, b, invalid[i].width, invalid[i].height, 0, 0);
		expect_rejected(wlr_scene_underscan_inverse, b, invalid[i].width, invalid[i].height, b->x, b->y);
	}
	const double bad[] = {NAN, INFINITY, -INFINITY};
	const map_point maps[] = {wlr_scene_underscan_forward, wlr_scene_underscan_inverse};
	for (size_t i = 0; i < sizeof(maps) / sizeof(maps[0]); ++i) {
		for (size_t j = 0; j < sizeof(bad) / sizeof(bad[0]); ++j) {
			expect_rejected(maps[i], &valid, 100, 50, bad[j], 10);
			expect_rejected(maps[i], &valid, 100, 50, 20, bad[j]);
		}
		double a = 123.0, b = -456.0;
		CHECK(!maps[i](&valid, 100, 50, 20, 10, NULL, &b));
		CHECK(b == -456.0);
		CHECK(!maps[i](&valid, 100, 50, 20, 10, &a, NULL));
		CHECK(a == 123.0);
		CHECK(!maps[i](&valid, 100, 50, 20, 10, &a, &a));
		CHECK(a == 123.0);
	}
}

static void scale_and_rotation(void) {
	const struct wlr_box landscape = {.x = 96, .y = 54, .width = 1728, .height = 972};
	const struct wlr_box portrait = {.x = 54, .y = 96, .width = 972, .height = 1728};
	const struct {
		double scale, logical_x, logical_y, projected_x, projected_y;
	} scaled[] = {
		{1.25, 384.0, 216.0, 528.0, 297.0},
		{1.5, 320.25, 180.5, 528.3375, 297.675},
		{1.42, 300.0, 200.0, 479.4, 309.6},
	};
	for (size_t i = 0; i < sizeof(scaled) / sizeof(scaled[0]); ++i) {
		const double scale = scaled[i].scale;
		double x, y, rx, ry;
		/* The real scene API consumes transformed physical pixels; scale
		 * is applied once at the caller boundary, then undone after inverse. */
		CHECK(wlr_scene_underscan_forward(&landscape, 1920, 1080,
			scaled[i].logical_x * scale, scaled[i].logical_y * scale, &x, &y));
		CHECK(near(x, scaled[i].projected_x) && near(y, scaled[i].projected_y));
		CHECK(wlr_scene_underscan_inverse(&landscape, 1920, 1080, x, y, &rx, &ry));
		CHECK(near(rx / scale, scaled[i].logical_x) && near(ry / scale, scaled[i].logical_y));
	}

	const struct {
		enum wl_output_transform transform;
		enum wl_output_transform inverse;
		int width, height;
		const struct wlr_box *inner;
		double scene_x, scene_y, buffer_x, buffer_y;
	} rotations[] = {
		{WL_OUTPUT_TRANSFORM_90, WL_OUTPUT_TRANSFORM_270, 1080, 1920, &portrait, 270, 480, 528, 783},
		{WL_OUTPUT_TRANSFORM_180, WL_OUTPUT_TRANSFORM_180, 1920, 1080, &landscape, 480, 270, 1392, 783},
		{WL_OUTPUT_TRANSFORM_270, WL_OUTPUT_TRANSFORM_90, 1080, 1920, &portrait, 270, 480, 1392, 297},
	};
	for (size_t i = 0; i < sizeof(rotations) / sizeof(rotations[0]); ++i) {
		const enum wl_output_transform reverse = wlr_output_transform_invert(rotations[i].transform);
		CHECK(reverse == rotations[i].inverse);
		struct wlr_box buffer_inner;
		wlr_box_transform(&buffer_inner, rotations[i].inner, reverse,
			rotations[i].width, rotations[i].height);
		CHECK(buffer_inner.x == 96 && buffer_inner.y == 54 &&
			buffer_inner.width == 1728 && buffer_inner.height == 972);
		double x, y;
		CHECK(wlr_scene_underscan_forward(rotations[i].inner, rotations[i].width, rotations[i].height,
			rotations[i].scene_x, rotations[i].scene_y, &x, &y));
		const struct wlr_fbox projected = {.x = x, .y = y, .width = 0, .height = 0};
		struct wlr_fbox buffer, back;
		wlr_fbox_transform(&buffer, &projected, reverse, rotations[i].width, rotations[i].height);
		CHECK(near(buffer.x, rotations[i].buffer_x) && near(buffer.y, rotations[i].buffer_y));
		wlr_fbox_transform(&back, &buffer, rotations[i].transform, 1920, 1080);
		CHECK(near(back.x, x) && near(back.y, y));
		double rx, ry;
		CHECK(wlr_scene_underscan_inverse(rotations[i].inner, rotations[i].width, rotations[i].height,
			back.x, back.y, &rx, &ry));
		CHECK(near(rx, rotations[i].scene_x) && near(ry, rotations[i].scene_y));
	}
}

int main(void) {
	const struct wlr_box view = {.x = 96, .y = 54, .width = 1728, .height = 972};
	const struct wlr_box portrait = {.x = 54, .y = 96, .width = 972, .height = 1728};
	/* Odd total margins use floor centering; cross-product rounding is valid. */
	const struct wlr_box odd = {.x = 64, .y = 36, .width = 1152, .height = 648};
	const struct wlr_box identity = {.x = 0, .y = 0, .width = 1920, .height = 1080};
	const struct wlr_box tiny = {.x = 0, .y = 0, .width = 1, .height = 1};
	const int limit = INT_MAX / 4;
	const struct wlr_box huge = {.x = (limit - limit/2)/2, .y = (limit - limit/2)/2,
		.width = limit/2, .height = limit/2};
	expect_anchor(&view, 1920, 1080, 0, 0, 96, 54);
	expect_anchor(&view, 1920, 1080, 480, 270, 528, 297);
	expect_anchor(&portrait, 1080, 1920, 270, 480, 297, 528);
	expect_anchor(&odd, 1281, 721, 640.5, 360.5, 640, 360);
	roundtrip_and_edges(&view, 1920, 1080);
	roundtrip_and_edges(&portrait, 1080, 1920);
	roundtrip_and_edges(&odd, 1281, 721);
	roundtrip_and_edges(&tiny, 1, 1);
	roundtrip_and_edges(&huge, limit, limit);
	invalid_inputs();
	scale_and_rotation();
	/* Identity after inset, then another independent inset: no global
	 * geometry or sticky helper state. NULL scene options are tested only
	 * by the scene source contract, not passed as a fake valid helper box. */
	expect_anchor(&identity, 1920, 1080, 480, 270, 480, 270);
	roundtrip_and_edges(&identity, 1920, 1080);
	expect_anchor(&view, 1920, 1080, 480, 270, 528, 297);
	expect_anchor(&identity, 1920, 1080, .25, .5, .25, .5);
	printf("UNDERSCAN_NATIVE_C_PASS checks=%u\n", checks);
	return EXIT_SUCCESS;
}
