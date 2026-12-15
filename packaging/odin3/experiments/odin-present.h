/* Private Sway package only. Track display feedback, never window content.
 * This table stays local to each output. It is read only while the Aurora
 * layer is mapped. No extra frame callbacks, timer, IPC event or log. */
#ifndef AURORA_ODIN_PRESENT_H
#define AURORA_ODIN_PRESENT_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define ODIN_HISTORY 120
#define ODIN_MAX_AGE_NS UINT64_C(2000000000)

struct odin_sample {
	uint64_t ns;
	bool hardware, direct, confirmed;
};
struct odin_snapshot {
	unsigned samples, hardware, direct, zero_copy;
};
struct odin_present {
	struct odin_sample samples[ODIN_HISTORY];
	struct odin_snapshot before;
	size_t next;
	bool pending, direct, visible;
	uint32_t commit;
};

static inline void odin_queue(struct odin_present *p, uint32_t seq, bool direct) {
	p->pending = !p->visible;
	p->commit = seq;
	p->direct = direct;
}

static inline void odin_complete(struct odin_present *p, uint32_t seq,
		uint64_t ns, bool presented, bool hardware, bool zero_copy) {
	if (!p->pending || p->commit != seq) {
		return; // Modesets, cursor-only commits and unmatched events.
	}
	p->pending = false;
	if (!ns || !presented || p->visible) {
		return;
	}
	// On a single GPU, DRM can mark the compositor's own framebuffer
	// ZERO_COPY. Only a direct scene on that exact commit counts.
	p->samples[p->next] = (struct odin_sample){
		.ns = ns,
		.hardware = hardware,
		.direct = p->direct,
		.confirmed = p->direct && hardware && zero_copy,
	};
	p->next = (p->next + 1) % ODIN_HISTORY;
}

static inline void odin_freeze(struct odin_present *p, uint64_t now_ns) {
	p->pending = false;
	p->visible = true;
	p->before = (struct odin_snapshot){0};
	for (size_t i = 0; i < ODIN_HISTORY; ++i) {
		const struct odin_sample *s = &p->samples[i];
		if (!s->ns || now_ns < s->ns || now_ns - s->ns > ODIN_MAX_AGE_NS) {
			continue;
		}
		++p->before.samples;
		p->before.hardware += s->hardware;
		p->before.direct += s->direct;
		p->before.zero_copy += s->confirmed;
	}
}

static inline void odin_clear(struct odin_present *p) {
	*p = (struct odin_present){0};
}

#endif
