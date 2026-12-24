// Unit tests for P01b emulation boundary validation and state-fence transitions.
import {test} from "node:test";
import assert from "node:assert/strict";
import {
  FENCE_STATES,
  EmulationFenceError,
  validateEmulatorPath,
  validateRomPath,
  validateDirectoryBoundary,
  validateEmulationLaunchSpec,
  createEmulationStateFence,
} from "./emulation_fence.js";

function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return {promise, resolve, reject};
}

test("P01b validateEmulatorPath enforces strict POSIX path, traversal, binary, and root boundaries", () => {
  assert.equal(validateEmulatorPath("/usr/bin/flatpak"), "/usr/bin/flatpak");
  assert.equal(
    validateEmulatorPath("/var/home/armada/Applications/melonDS.AppImage", {
      allowedRoots: ["/var/home/armada/Applications", "/usr/bin"],
    }),
    "/var/home/armada/Applications/melonDS.AppImage",
  );

  const cases = [
    [null, "EMPTY_PATH"],
    [undefined, "EMPTY_PATH"],
    ["", "EMPTY_PATH"],
    ["   ", "EMPTY_PATH"],
    [123, "INVALID_TYPE"],
    [{}, "INVALID_TYPE"],
    [" /usr/bin/flatpak", "WHITESPACE_BOUNDARY"],
    ["/usr/bin/flatpak ", "WHITESPACE_BOUNDARY"],
    ["/" + "a".repeat(1025), "PATH_TOO_LONG"],
    ["/usr/bin/emu\0bin", "CONTROL_CHARS"],
    ["/usr/bin/emu\nbin", "CONTROL_CHARS"],
    ["/usr/bin/\u202eemu", "CONTROL_CHARS"],
    ["flatpak", "RELATIVE_PATH"],
    ["./melonDS.AppImage", "RELATIVE_PATH"],
    ["/usr/bin/flatpak/", "TRAILING_SLASH"],
    ["/", "FORBIDDEN_ROOT"],
    ["/var/home/armada/../etc/passwd", "PATH_TRAVERSAL"],
    ["/var/home/armada/./emu", "PATH_TRAVERSAL"],
    ["/var/home/armada//emu", "PATH_TRAVERSAL"],
    ["/var/home/armada\\..\\etc\\passwd", "PATH_TRAVERSAL"],
    ["/var/home/armada/%2e%2e/etc/passwd", "ENCODED_TRAVERSAL"],
    ["/var/home/armada/%2E%2E/etc/passwd", "ENCODED_TRAVERSAL"],
    ["/var/home/armada/%2fetc/passwd", "ENCODED_TRAVERSAL"],
    ["/var/home/armada/emu%00.AppImage", "ENCODED_TRAVERSAL"],
    ["/var/home/armada/emu;id", "FORBIDDEN_CHARS"],
    ["/var/home/armada/$(id)", "FORBIDDEN_CHARS"],
    ["/etc/passwd", "FORBIDDEN_ROOT"],
    ["/proc/self/exe", "FORBIDDEN_ROOT"],
    ["/sys/class/power_supply/bat", "FORBIDDEN_ROOT"],
    ["/dev/sda1", "FORBIDDEN_ROOT"],
    ["/boot/vmlinuz", "FORBIDDEN_ROOT"],
    ["/root/emu", "FORBIDDEN_ROOT"],
    ["/run/vela-npu/power", "FORBIDDEN_ROOT"],
    ["/run/vela-npu/power/mode", "FORBIDDEN_ROOT"],
    ["/usr/bin/sudo", "FORBIDDEN_BINARY"],
    ["/bin/su", "FORBIDDEN_BINARY"],
    ["/usr/bin/pkexec", "FORBIDDEN_BINARY"],
    ["/bin/sh", "FORBIDDEN_BINARY"],
    ["/bin/bash", "FORBIDDEN_BINARY"],
  ];

  for (const [badPath, expectedCode] of cases) {
    assert.throws(
      () => validateEmulatorPath(badPath),
      err => err instanceof EmulationFenceError && err.code === expectedCode && err.field === "emulatorPath",
      `expected ${expectedCode} for ${JSON.stringify(badPath)}`,
    );
  }

  // Prefix-confusion attack: /var/home/armada/Applications-evil must NOT match /var/home/armada/Applications!
  assert.throws(
    () => validateEmulatorPath("/var/home/armada/Applications-evil/emu", {
      allowedRoots: ["/var/home/armada/Applications"],
    }),
    err => err instanceof EmulationFenceError && err.code === "OUTSIDE_ALLOWED_ROOT",
  );
});

test("P01b validateRomPath and validateDirectoryBoundary enforce containment, extensions, and traversal checks", () => {
  const roots = ["/var/home/armada/Emulation/roms", "/run/media/odin/sd/roms"];
  const exts = [".nds", ".sfc", "iso", ".chd"];

  assert.equal(
    validateRomPath("/var/home/armada/Emulation/roms/nds/Mario Kart DS.NDS", {
      allowedRoots: roots,
      allowedExtensions: exts,
    }),
    "/var/home/armada/Emulation/roms/nds/Mario Kart DS.NDS",
  );

  // Prefix-confusion attack and root-directory-itself rejected as ROM file.
  for (const outside of [
    "/var/home/armada/Emulation/roms-evil/game.nds",
    "/var/home/armada/Emulation/roms",
    "/tmp/game.nds",
  ]) {
    assert.throws(
      () => validateRomPath(outside, {allowedRoots: roots, allowedExtensions: exts}),
      err => err instanceof EmulationFenceError && err.code === "OUTSIDE_ALLOWED_ROOT",
    );
  }

  // Invalid extensions and hidden dot-only filenames rejected cleanly.
  for (const badExt of [
    "/var/home/armada/Emulation/roms/nds/payload.sh",
    "/var/home/armada/Emulation/roms/nds/.nds",
    "/var/home/armada/Emulation/roms/nds/noext",
  ]) {
    assert.throws(
      () => validateRomPath(badExt, {allowedRoots: roots, allowedExtensions: exts}),
      err => err instanceof EmulationFenceError && err.code === "INVALID_EXTENSION",
    );
  }

  // Directory boundary allows exact root or child with single trailing slash stripped.
  assert.equal(
    validateDirectoryBoundary("/var/home/armada/Emulation/roms/", {allowedRoots: roots}),
    "/var/home/armada/Emulation/roms",
  );
  assert.equal(validateDirectoryBoundary("", {allowEmpty: true}), "");
  assert.throws(
    () => validateDirectoryBoundary("/var/home/armada/Emulation/roms-evil", {allowedRoots: roots}),
    err => err instanceof EmulationFenceError && err.code === "OUTSIDE_ALLOWED_ROOT",
  );
});

test("P01b validateEmulationLaunchSpec validates all fields atomically with Steam-parity and strict modes", () => {
  const valid = validateEmulationLaunchSpec({
    name: "melonDS",
    emulatorPath: "/var/home/armada/Applications/melonDS.AppImage",
    romPath: "/var/home/armada/Emulation/roms/nds/game.nds",
    romDir: "/var/home/armada/Applications/",
    launchOptions: "/usr/libexec/armada/armada-game-launch %command%",
  }, {
    allowedEmulatorRoots: ["/var/home/armada/Applications"],
    allowedRomRoots: ["/var/home/armada/Emulation/roms", "/var/home/armada/Applications"],
    allowedRomExtensions: [".nds"],
    allowCommand: true,
  });
  assert.ok(Object.isFrozen(valid));
  assert.equal(valid.romDir, "/var/home/armada/Applications");

  // Strict mode rejects %command% cleanly with EmulationFenceError.
  assert.throws(
    () => validateEmulationLaunchSpec({
      name: "melonDS",
      emulatorPath: "/var/home/armada/Applications/melonDS.AppImage",
      romPath: "/var/home/armada/Emulation/roms/nds/game.nds",
      launchOptions: "/usr/libexec/armada/armada-game-launch %command%",
    }, {allowCommand: false}),
    err => err instanceof EmulationFenceError && err.code === "INVALID_LAUNCH_OPTIONS" && err.field === "launchOptions",
  );

  assert.throws(
    () => validateEmulationLaunchSpec(null),
    err => err instanceof EmulationFenceError && err.code === "INVALID_SPEC",
  );
});

test("P01b createEmulationStateFence enforces legal transitions and never corrupts state on invalid inputs", async () => {
  const appid = 0xf0012345;
  const appKey = "melonds";
  const fence = createEmulationStateFence({
    allowedEmulatorRoots: ["/var/home/armada/Applications"],
    allowedRomRoots: ["/var/home/armada/Emulation/roms"],
    allowedRomExtensions: [".nds"],
    allowCommand: true,
  });

  // Initial snapshot is clean.
  assert.deepEqual(fence.snapshot(), {
    state: FENCE_STATES.IDLE,
    epoch: 0,
    visible: true,
    readOnly: false,
    disposed: false,
    observedCount: 0,
    pendingRemovalCount: 0,
  });

  // Illegal transitions throw descriptive errors without corrupting state or epoch.
  for (const illegal of [null, undefined, "", "bogus", FENCE_STATES.CLEARING, FENCE_STATES.IDLE]) {
    assert.throws(
      () => fence.transition(illegal),
      err => err instanceof EmulationFenceError && err.code === "INVALID_STATE_TRANSITION",
    );
    assert.equal(fence.snapshot().state, FENCE_STATES.IDLE);
    assert.equal(fence.snapshot().epoch, 0);
  }

  // Observe valid shortcuts.
  await fence.observe(() => Promise.resolve({shortcuts: {[appKey]: appid}}));
  assert.equal(fence.snapshot().state, FENCE_STATES.IDLE);
  assert.equal(fence.snapshot().observedCount, 1);

  // Invalid add spec fails BEFORE mutating state, epoch, or calling dispatch!
  let dispatched = 0;
  assert.throws(
    () => fence.add({
      name: "melonDS",
      emulatorPath: "/var/home/armada/Applications/../etc/passwd",
      romPath: "/var/home/armada/Emulation/roms/game.nds",
    }, () => { dispatched++; return 0xf0012346; }),
    err => err instanceof EmulationFenceError && err.code === "PATH_TRAVERSAL",
  );
  assert.equal(dispatched, 0);
  assert.equal(fence.snapshot().state, FENCE_STATES.IDLE);
  assert.equal(fence.snapshot().epoch, 0);
  assert.equal(fence.snapshot().observedCount, 1);

  // Sync throw inside add rolls back state cleanly (no wedge in ADDING!).
  assert.throws(
    () => fence.add(() => { throw new Error("sync boom"); }),
    /sync boom/,
  );
  assert.equal(fence.snapshot().state, FENCE_STATES.IDLE);

  // Async rejection inside remove rolls back pendingRemovalCount and state cleanly.
  const failedRemove = deferred();
  const rmPromise = fence.remove(appid, () => failedRemove.promise);
  assert.equal(fence.snapshot().state, FENCE_STATES.REMOVING);
  assert.equal(fence.snapshot().pendingRemovalCount, 1);
  failedRemove.resolve(false);
  await assert.rejects(rmPromise, err => err instanceof EmulationFenceError && err.code === "REMOVAL_NOT_VERIFIED");
  // Wait microtask for catch cleanup.
  await Promise.resolve();
  assert.equal(fence.snapshot().state, FENCE_STATES.IDLE);
  assert.equal(fence.snapshot().pendingRemovalCount, 0);
  assert.equal(fence.snapshot().observedCount, 1);

  // Invalid clear args fail cleanly without touching observed shortcuts.
  for (const badArgs of [null, [], [appKey, false], ["bad/../key", false, null], [appKey, true, null], [appKey, false, appid]]) {
    await assert.rejects(
      fence.clear(badArgs, () => true),
      err => err instanceof EmulationFenceError && err.code === "INVALID_CLEAR_ARGS",
    );
  }
  assert.equal(fence.snapshot().observedCount, 1);

  // Full verified remove -> clear lifecycle succeeds cleanly and returns to IDLE.
  const okRemove = deferred();
  const r2 = fence.remove(appid, () => okRemove.promise);
  let cleared = false;
  const c2 = fence.clear([appKey, false, null], () => { cleared = true; return true; });
  assert.equal(cleared, false);
  okRemove.resolve(true);
  assert.equal(await r2, true);
  assert.equal(await c2, true);
  assert.equal(cleared, true);
  assert.equal(fence.snapshot().state, FENCE_STATES.IDLE);
  assert.equal(fence.snapshot().observedCount, 0);
  assert.equal(fence.snapshot().pendingRemovalCount, 0);
});

test("P01b state fence enforces hidden, terminal read-only, and terminal disposed invariants", async () => {
  const appid = 0xf0012345;
  const fence = createEmulationStateFence();
  await fence.observe(() => Promise.resolve({shortcuts: {melonds: appid}}));

  // Hiding clears observed bindings and blocks writes until visible again.
  fence.setVisible(false);
  assert.equal(fence.snapshot().state, FENCE_STATES.HIDDEN);
  assert.equal(fence.snapshot().observedCount, 0);
  assert.throws(() => fence.add(() => 0xf0012346), err => err.code === "FENCE_HIDDEN");
  fence.setVisible(true);
  assert.equal(fence.snapshot().state, FENCE_STATES.IDLE);

  // Read-only is terminal for writes and cannot transition back to IDLE.
  fence.restrict();
  assert.equal(fence.snapshot().state, FENCE_STATES.READ_ONLY);
  assert.equal(fence.snapshot().readOnly, true);
  assert.throws(() => fence.transition(FENCE_STATES.IDLE), err => err.code === "INVALID_STATE_TRANSITION");
  assert.throws(() => fence.add(() => 0xf0012346), err => err.code === "FENCE_READ_ONLY");
  // setVisible cannot escape READ_ONLY.
  fence.setVisible(false);
  fence.setVisible(true);
  assert.equal(fence.snapshot().state, FENCE_STATES.READ_ONLY);

  // Dispose is completely terminal.
  fence.dispose();
  assert.equal(fence.snapshot().state, FENCE_STATES.DISPOSED);
  assert.equal(fence.snapshot().disposed, true);
  assert.throws(() => fence.transition(FENCE_STATES.IDLE), err => err.code === "INVALID_STATE_TRANSITION");
  assert.throws(() => fence.setVisible(true), err => err.code === "FENCE_DISPOSED");
  assert.throws(() => fence.observe(() => ({shortcuts: {}})), err => err.code === "FENCE_DISPOSED");
  assert.throws(() => fence.add(() => 0xf0012346), err => err.code === "FENCE_DISPOSED");
});
