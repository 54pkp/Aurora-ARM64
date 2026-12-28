#include <assert.h>
#include "odin-present.h"
#include "odin-live-output.h"

static void test_live_output(void) {
	struct odin_live_output p = {0}, other = {0};
	uint64_t activation = odin_live_next_activation(0, 100);
	odin_live_reset(&p, activation);
	odin_live_reset(&other, odin_live_next_activation(activation, 100));
	assert(p.activation == 100 && other.activation == 101);
	assert(p.direct == ODIN_LIVE_UNKNOWN && !p.present_ns);
	odin_live_queue(&p, 8, 200, true);
	odin_live_complete(&p, 7, 199, true, true, true);
	assert(p.pending && p.direct == ODIN_LIVE_UNKNOWN);
	odin_live_complete(&p, 8, 201, true, true, true);
	assert(!p.pending && p.direct == ODIN_LIVE_DIRECT && p.commit_seq == 8 && p.present_ns == 201);
	assert(other.direct == ODIN_LIVE_UNKNOWN && !other.pending);
	// Same-device composed hardware feedback may also carry ZERO_COPY.
	odin_live_queue(&p, 9, 210, false);
	odin_live_complete(&p, 9, 211, true, true, true);
	assert(p.direct == ODIN_LIVE_COMPOSED && p.commit_seq == 9);
	odin_live_queue(&p, 10, 220, true);
	odin_live_complete(&p, 10, 221, true, true, false);
	assert(p.direct == ODIN_LIVE_UNKNOWN && !p.present_ns);
	odin_live_queue(&p, 11, 230, false);
	odin_live_complete(&p, 11, 231, true, false, true);
	assert(p.direct == ODIN_LIVE_UNKNOWN);
	odin_live_queue(&p, 12, 240, false);
	odin_live_complete(&p, 12, 241, false, true, true);
	assert(p.direct == ODIN_LIVE_UNKNOWN);
	odin_live_queue(&p, 13, 250, true);
	odin_live_complete(&p, 13, 0, true, true, true);
	assert(p.direct == ODIN_LIVE_UNKNOWN && !p.pending);
	odin_live_queue(&p, UINT32_MAX, 260, true);
	odin_live_complete(&p, UINT32_MAX, 261, true, true, true);
	odin_live_queue(&p, 0, 270, false);
	odin_live_complete(&p, 0, 271, true, true, false);
	assert(p.direct == ODIN_LIVE_COMPOSED && p.commit_seq == 0 && p.present_ns == 271);
	// Reconnect or mode change changes activation and invalidates the ACK,
	// including a reused/wrapped commit number from an older activation.
	odin_live_queue(&p, 14, 280, true);
	odin_live_reset(&p, odin_live_next_activation(other.activation, 290));
	assert(p.activation == 290 && !p.pending && !p.present_ns);
	odin_live_queue(&p, 14, 300, true);
	odin_live_complete(&p, 14, 281, true, true, true);
	assert(p.pending && p.direct == ODIN_LIVE_UNKNOWN);
	odin_live_complete(&p, 14, 301, true, true, true);
	assert(p.direct == ODIN_LIVE_DIRECT && p.activation == 290);
	odin_live_forget(&p); // implicit/unclassified buffer
	assert(p.activation == 290 && p.direct == ODIN_LIVE_UNKNOWN && !p.present_ns);
	// Independent from menu freeze: both pre-menu and current output
	// feedback remain separate and may legitimately disagree.
	struct odin_present history = {0};
	odin_queue(&history, 1, true);
	odin_complete(&history, 1, 310, true, true, true);
	odin_freeze(&history, 312);
	odin_live_queue(&p, 16, 313, false);
	odin_live_complete(&p, 16, 314, true, true, true);
	assert(history.before.zero_copy == 1 && p.direct == ODIN_LIVE_COMPOSED);
	odin_live_queue(&p, 17, 320, true);
	odin_live_queue(&p, 18, 321, false);
	assert(p.direct == ODIN_LIVE_UNKNOWN && p.pending);
	odin_live_complete(&p, 17, 320, true, true, true);
	assert(p.pending);
	odin_live_complete(&p, 18, 322, true, true, false);
	assert(p.direct == ODIN_LIVE_COMPOSED);
}

int main(void) {
	test_live_output();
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
