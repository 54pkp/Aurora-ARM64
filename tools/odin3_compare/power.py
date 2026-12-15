"""只读、限时采样单个电池的放电功率。需先确认设备属性的单位。"""

import argparse
import json
import re
import sys
import time
from math import isfinite
from pathlib import Path

from .inputs import require


def reading(battery, source):
    """Return signed watts. Refuse source switches and non-discharge samples."""
    def read(key):
        return (battery / key).read_text(encoding="ascii").strip()

    def number(key):
        value = read(key)
        require(re.fullmatch(r"[+-]?[0-9]{1,20}", value), "电池属性不是有效整数")
        return int(value)

    require(read("type") == "Battery", "所选设备不是电池")
    require(read("status") == "Discharging", "电池未处于放电状态")
    if source == "power-uw":
        watts = number("power_now") / 1e6
    else:
        require(source == "current-ua-voltage-uv", "未指定功率来源")
        voltage = number("voltage_now")
        require(voltage > 0, "无有效电压")
        watts = number("current_now") * voltage / 1e12
    require(read("status") == "Discharging", "采样期间电池状态改变")
    require(watts != 0, "读到零功率，无法核实放电")
    return watts


def sample(read_watts, seconds, clock=time.monotonic, sleep=time.sleep, *, trace=None):
    """Optionally retain local midpoint times in ns. Never print absolute times."""
    require(type(seconds) is int and 1 <= seconds <= 3600, "采样秒数须在 1 至 3600 之间")
    require(trace is None or (type(trace) is list and not trace), "本轮需要空的本地时间列表")
    start = clock()
    previous_end = start
    energy = 0.0
    values = []
    times = []
    unchanged = 0
    plateau = longest = max_lag = max_read = 0.0
    intervals = []
    for i in range(seconds + 1):
        if i:
            now = clock()
            require(now >= previous_end, "单调时钟回退")
            delay = start + i - now
            require(delay > 0, "采样进度落后，停止本轮")
            sleep(delay)
        before = clock()
        require(before >= start + i, "采样早于计划或时钟回退")
        value = read_watts()
        after = clock()
        require(0 <= after - before <= 0.25, "单次传感器读取超过 250 ms")
        require(type(value) in (int, float) and isfinite(value) and value != 0,
                "需要非零有限功率")
        previous_end = after
        at = (before + after) / 2
        max_lag = max(max_lag, at - (start + i))
        max_read = max(max_read, after - before)
        if trace is not None:
            times.append(round(at * 1e9))
        if values:
            dt = at - last
            require(0.5 <= dt <= 1.5, "采样间隔偏差过大")
            require(values[-1] * value > 0, "电流或功率符号发生变化")
            intervals.append(dt)
            if value == values[-1]:
                unchanged += 1
                plateau += dt
                longest = max(longest, plateau)
            else:
                plateau = 0.0
            energy += (abs(values[-1]) + abs(value)) * dt / 2
        else:
            first = at
        values.append(value)
        last = at
    elapsed = last - first
    warnings = ["仅为单个电池传感器的放电估算，未确认整机功耗或每帧能耗"]
    if elapsed < 59.5:
        warnings.append("采样不足约一分钟，避免用于功耗比较")
    if len(set(values)) == 1:
        warnings.append("全程读数相同，请核查传感器更新周期")
    elif unchanged:
        warnings.append("存在相邻等值读数，请核查更新周期，不能据此认定独立采样或缓存陈旧")
    if trace is not None:
        trace.extend(times)
    return dict(samples=len(values), seconds=round(elapsed, 4),
                unchanged_intervals=unchanged, longest_unchanged_s=round(longest, 6),
                interval_s=[round(min(intervals), 6), round(max(intervals), 6)],
                max_midpoint_lag_ms=round(max_lag * 1000, 3),
                max_read_ms=round(max_read * 1000, 3),
                average_w=round(energy / elapsed, 6), energy_j=round(energy, 6),
                warnings=warnings)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--battery", required=True, help="power_supply 下的电池名称")
    parser.add_argument("--source", required=True, choices=("power-uw", "current-ua-voltage-uv"))
    parser.add_argument("--seconds", type=int, required=True, help="采样时长（1 到 3600 秒）")
    args = parser.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9_-]{1,64}", args.battery):
        parser.error("电池名称无效")
    battery = Path("/sys/class/power_supply") / args.battery
    try:
        result = sample(lambda: reading(battery, args.source), args.seconds)
    except (OSError, UnicodeError, OverflowError) as exc:
        parser.error(f"电池属性无法读取或无效（{type(exc).__name__}）")
    except ValueError as exc:
        parser.error(str(exc))
    except KeyboardInterrupt:
        return 130
    print(json.dumps(dict(source=args.source, **result), ensure_ascii=False, allow_nan=False))
    return 0


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    sys.exit(main())
