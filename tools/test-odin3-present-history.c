#include <assert.h>
#include "odin-present.h"

int main(void) {
	struct odin_present p = {0};
	// Same-device composed buffers can also carry all present flags.
	odin_queue(&p, 6, false);
	odin_complete(&p, 6, 10, true, true, true);
	odin_queue(&p, 7, true);
	odin_complete(&p, 6, 11, true, true, true);
	odin_complete(&p, 7, 12, false, true, true);
	odin_complete(&p, 7, 13, true, true, true);
	odin_queue(&p, 8, true);
	odin_complete(&p, 8, 14, true, false, true);
	odin_queue(&p, 9, true);
	odin_complete(&p, 9, 15, true, true, false);
	odin_queue(&p, UINT32_MAX, true);
	odin_complete(&p, UINT32_MAX, 16, true, true, true);
	odin_queue(&p, 0, true);
	odin_complete(&p, 0, 17, true, true, true);
	odin_freeze(&p, 18);
	assert(p.visible && p.before.samples == 5 && p.before.hardware == 4);
	assert(p.before.direct == 4 && p.before.zero_copy == 2);
	odin_queue(&p, 1, true);
	odin_complete(&p, 1, 20, true, true, true);
	assert(p.before.samples == 5 && !p.pending);
	odin_clear(&p);
	assert(!p.visible && !p.before.samples && !p.pending);
	for (uint32_t i = 1; i <= 180; ++i) {
		odin_queue(&p, i, i > 120);
		odin_complete(&p, i, i, true, true, true);
	}
	odin_freeze(&p, 199);
	assert(p.before.samples == 120 && p.before.zero_copy == 60);
	odin_clear(&p);
	odin_queue(&p, 1, true);
	odin_complete(&p, 1, 3, true, true, true);
	odin_queue(&p, 2, true);
	odin_complete(&p, 2, ODIN_MAX_AGE_NS + 6, true, true, true);
	odin_freeze(&p, ODIN_MAX_AGE_NS + 4);
	assert(!p.before.samples);
	return 0;
}
