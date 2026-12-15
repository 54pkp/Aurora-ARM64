"""Check local acquisition windows against raw odin3-present rows. No sensor access."""

from .inputs import require


def audit_window(probe, capture):
    """Use one private round tag on both records and Linux CLOCK_MONOTONIC (1).

    capture contains the sample() result, its optional local midpoint list and
    [time_ns, actual_brightness] pairs from the same round. Do not serialize
    raw records into the report. The battery boundary is never upgraded.
    """
    try:
        return _audit(probe, capture)
    except (KeyError, IndexError, TypeError, AttributeError, OverflowError) as exc:
        raise ValueError("缺少逐帧、功耗或亮度记录，不能核对同窗") from exc


def _audit(probe, capture):
    tag = capture["round_id"]
    require(type(tag) is str and tag.strip() and probe["round_id"] == tag, "回合标记不符")
    require(all(type(d["clock_id"]) is int and d["clock_id"] == 1 for d in (probe, capture)),
            "须使用同一单调时钟")
    require(probe["protocol"] == "wp_presentation" and probe["scope"] == "physical_opt_in"
            and probe["ok"] is True and probe["fullscreen"] is True, "需要标注实体测试模式的成功全屏探针记录")

    points = capture["midpoints_ns"]
    summary = capture["summary"]
    require(type(summary["samples"]) is int and 2 <= len(points) == summary["samples"] <= 3601
            and all(type(t) is int and t >= 0 for t in points)
            and all(500_000_000 <= b - a <= 1_500_000_000 for a, b in zip(points, points[1:])),
            "功耗采样点不完整或时间顺序异常")
    start, end = points[0], points[-1]
    deltas = [(b - a) / 1e9 for a, b in zip(points, points[1:])]
    require(abs((end - start) / 1e9 - summary["seconds"]) <= 0.000051
            and len(summary["interval_s"]) == 2
            and all(abs(recorded - observed) <= 0.00000051 for recorded, observed in
                    zip(summary["interval_s"], (min(deltas), max(deltas)))),
            "积分时长或间隔范围与采样中点不符")

    light = capture["actual_brightness"]
    require(len(light) >= 2 and all(type(t) is int and t >= 0 and type(v) is int and v > 0
                                    for t, v in light), "缺少有效的实际背光读数")
    require(light[0][0] <= start < end <= light[-1][0]
            and all(0 < b[0] - a[0] <= 1_500_000_000 for a, b in zip(light, light[1:])),
            "背光采样未覆盖功耗窗口或存在空档")
    require(len({v for _, v in light}) == 1, "观测到背光变化，须分轮复测")

    cols = probe["columns"]
    frames = probe["frames"]
    total = probe["measured"]
    require(all(type(total[key]) is int and total[key] >= 0
                for key in ("submitted", "presented", "timed_out", "discarded"))
            and len(set(cols)) == len(cols) and len(frames) == total["submitted"]
            and all(len(row) == len(cols) for row in frames), "帧序列不完整")
    stamps = []
    last_submit = -1
    for row in frames:
        f = dict(zip(cols, row))
        submit, present = f["submit_ns"], f["present_ns"]
        require(type(submit) is int and submit > last_submit, "提交次序无效")
        last_submit = submit
        if f["state"] == "discarded":
            require(present is None, "丢弃帧带有呈现时刻")
            continue
        require(f["state"] == "presented" and type(present) is int and present >= submit
                and (not stamps or present > stamps[-1]), "反馈缺失、重复或乱序")
        stamps.append(present)
    require(stamps and len(stamps) == total["presented"] and total["timed_out"] == 0
            and len(stamps) + total["discarded"] == len(frames), "呈现与丢弃计数不符")
    require(stamps[0] <= start < end <= stamps[-1], "功耗窗口超出正式呈现范围，不能外推")
    shown = sum(start <= t < end for t in stamps)
    require(shown > 0, "窗口内无实际呈现")
    return dict(seconds=summary["seconds"], presented=shown, brightness_raw=light[0][1],
                warnings=[*summary["warnings"],
                          "仅核对同窗探针反馈和背光采样点，不能证明实体直出、连续亮度或整机供电边界"])
