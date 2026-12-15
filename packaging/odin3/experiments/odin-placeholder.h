#ifndef AURORA_ODIN_PLACEHOLDER_H
#define AURORA_ODIN_PLACEHOLDER_H
#include <stdbool.h>
#include <stddef.h>
#include <string.h>

// Only the private supervisor's exact automatic rule. Client requests and
// explicit IPC commands must always keep their original handling.
static inline bool odin_placeholder_rule(const char *enabled,
		const char *criteria, const char *command, int width, int height) {
	return width == 1 && height == 1 && enabled && strcmp(enabled, "1") == 0
		&& criteria && strcmp(criteria, "[tiling]") == 0
		&& command && strcmp(command, "fullscreen enable") == 0;
}

// An ID rather than a container pointer survives destruction safely.
// Never replay a deferred rule over a different foreground window.
static inline bool odin_placeholder_ready(size_t *waiting, size_t foreground,
		int width, int height) {
	if (*waiting == 0 || foreground != *waiting) {
		*waiting = 0;
		return false;
	}
	if (width <= 1 || height <= 1) {
		return false;
	}
	*waiting = 0;
	return true;
}
#endif
