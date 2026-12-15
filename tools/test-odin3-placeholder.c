#include <assert.h>
#include "odin-placeholder.h"

int main(void) {
	const char *rule = "[tiling]", *cmd = "fullscreen enable";
	assert(odin_placeholder_rule("1", rule, cmd, 1, 1));
	assert(!odin_placeholder_rule(NULL, rule, cmd, 1, 1));
	assert(!odin_placeholder_rule("0", rule, cmd, 1, 1));
	assert(!odin_placeholder_rule("1", rule, cmd, 1, 2));
	assert(!odin_placeholder_rule("1", rule, cmd, 1920, 1080));
	assert(!odin_placeholder_rule("1", "[floating]", cmd, 1, 1));
	assert(!odin_placeholder_rule("1", rule, "fullscreen disable", 1, 1));
	size_t pending = 17;
	assert(!odin_placeholder_ready(&pending, 17, 1, 1));
	assert(!odin_placeholder_ready(&pending, 17, 1920, 1));
	assert(pending == 17);
	assert(odin_placeholder_ready(&pending, 17, 1920, 1080));
	assert(!odin_placeholder_ready(&pending, 17, 1920, 1080));
	pending = 17;
	assert(!odin_placeholder_ready(&pending, 21, 1920, 1080));
	assert(!odin_placeholder_ready(&pending, 17, 1920, 1080));
	pending = 17;
	assert(!odin_placeholder_ready(&pending, 0, 1, 1));
	assert(!odin_placeholder_ready(&pending, 17, 1280, 720));
	return 0;
}
