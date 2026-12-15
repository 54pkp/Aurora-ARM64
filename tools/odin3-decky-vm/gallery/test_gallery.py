"""Protocol negatives run without WebKit or a real plugin."""
import asyncio
from pathlib import Path
import runpy
import unittest
import zlib

HERE = Path(__file__).resolve().parent
gallery = runpy.run_path(str(HERE / "check.py"))
png = runpy.run_path(str(HERE / "test_pixels.py"))
wire = gallery["wire"]
Failure = gallery["helpers"]["Failure"]


def fixture(i):
    return dict(type="warning", code="gallery", index=i, ok=True,
                target="toggle toggle slider slider slider open row1 row22 row7 choice row7 open slider slider".split()[i],
                x=25, y=40, depth=([0]*6 + [1, 1, 1, 2, 1, 0, 0, 0])[i],
                scroll=([0]*7 + [700, 300, 0, 300, 0, 0, 0])[i],
                direction=([0]*7 + [1, -1, -1, 1, -1, 0, 0])[i],
                enabled="true" if i else "false", value=20 if i < 3 else 25 if i == 3 else 30,
                slider=0 if i < 3 else 1 if i == 3 else 2, toggle=int(i > 0),
                modal=int(i > 5), menu=int(i > 8), unexpected=0)


def frame(i):
    raw = bytearray(png["SIZE"])
    offset = (590*3 + 1)*40 + 1 + 25*3
    raw[offset:offset+3] = bytes([20+15*i, 205, 127])
    image = png["image"](zlib.compress(raw))
    return wire(dict(type="frame", bytes=len(image))) + image


class Gallery(unittest.IsolatedAsyncioTestCase):
    @classmethod
    def setUpClass(cls):
        cls.frames = [frame(i) for i in range(14)]
        cls.end = wire(dict(type="disposed", dismounted=True, revoked=None))

    async def replay(self, *, stale=False, back=True, end=None):
        reader = asyncio.StreamReader()
        reader.feed_data(wire(dict(type="mounted", routeCount=0, alwaysRender=False)))
        for i in range(14):
            if i == 13 and back:
                reader.feed_data(wire({"type": "back"}))
            reader.feed_data(wire(fixture(i)))
            reader.feed_data(self.frames[0 if stale and i == 8 else i])
        reader.feed_data(self.end if end is None else end)
        reader.feed_eof()

        class Sink:
            commands = []

            def write(self, data):
                self.commands.extend(gallery["packet"](line) for line in data.splitlines())

            async def drain(self):
                pass

        writer = Sink()
        frames = await gallery["drive"](reader, writer, {})
        self.assertEqual(writer.commands[0]["action"], "boot")
        self.assertEqual(writer.commands[-1], {"action": "dispose"})
        self.assertEqual([c["data"] for c in writer.commands if c["action"] == "key"],
                         "accept down right right down accept".split() + ["down"]*21 + ["up"]*15
                         + "accept back back up back".split())
        self.assertEqual(frames, 14)

    async def test_webkit_handoff_packets_and_strict_close(self):
        class Sink:
            def __init__(self):
                self.commands = []

            def write(self, data):
                self.commands.extend(gallery["packet"](line) for line in data.splitlines())

            async def drain(self):
                pass

        async def exchange(fault=None):
            reader = asyncio.StreamReader()
            reader.feed_data(wire(dict(type="mounted", routeCount=0, alwaysRender=False)))
            for i, clicks in enumerate([[0, 0], [0, 1], [0, 1], [1, 1], [1, 1], [1, 1], [1, 2]]):
                event = dict(type="warning", code="handoff", index=i, ok=True, clicks=clicks)
                if i != 4:
                    event.update(x=25, y=40, tx=302, ty=156)
                if fault == "back" and i == 4:
                    reader.feed_data(wire(dict(type="back")))
                if fault == "extra" and i == 5:
                    event["clicks"] = [1, 2]
                if fault == "bounds" and i == 1:
                    event["tx"] = True
                reader.feed_data(wire(event))
                if i != 4:
                    reader.feed_data(self.frames[0 if fault == "stale" and i == 2 else i])
            if fault != "fault":
                reader.feed_data(wire(dict(type="error", message="Decky session changed")))
            if fault != "missing":
                reader.feed_data(self.end)
            if fault == "late":
                reader.feed_data(self.frames[0])
            reader.feed_eof()
            writer = Sink()
            frames = await gallery["drive"](reader, writer, {}, check_handoff=True)
            self.assertEqual(frames, 6)
            commands = writer.commands
            self.assertIn(dict(action="key", data="back"), commands)
            self.assertEqual([c["data"] for c in commands if c["action"] == "visible"], [False, True])
            self.assertEqual([c["data"] for c in commands if c["action"] == "update"],
                             [{"language": "spanish"}, {"accountScope": "sample-b"}])
            self.assertEqual([c["data"] for c in commands if c["action"] == "pointer"],
                             [dict(kind=k, x=302, y=156) for k in ["down", "up"] * 3])
            self.assertEqual([c["action"] for c in commands[-3:]], ["dispose", "emit", "key"])

        await exchange()
        for fault in ("extra", "bounds", "stale", "fault", "missing", "late", "back"):
            with self.subTest(fault=fault), self.assertRaises(Failure):
                await exchange(fault)

    async def test_full_exchange(self):
        await self.replay()

    async def test_reject_stale_pixels_missing_back_and_bad_disposal(self):
        for change in (dict(stale=True), dict(back=False), dict(end=b""),
                       dict(end=self.end*2), dict(end=self.end.replace(b"true", b"false"))):
            with self.subTest(keys=list(change)), self.assertRaises(Failure):
                await self.replay(**change)
            await asyncio.sleep(0)

    def test_reject_false_success(self):
        for step, key, bad in [(8, "target", "row6"), (8, "ok", False), (9, "depth", 1),
                               (1, "toggle", True), (2, "slider", 1), (4, "value", 25),
                               (7, "scroll", 0), (8, "scroll", 700), (10, "scroll", 299),
                               (10, "unexpected", 1), (3, "y", 700), (13, "index", 12)]:
            with self.subTest(step=step, key=key), self.assertRaises(Failure):
                state = fixture(step)
                state[key] = bad
                gallery["verify"](step, state, [fixture(i)["scroll"] for i in range(step)])


if __name__ == "__main__":
    unittest.main()
