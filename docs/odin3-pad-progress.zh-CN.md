# Odin 3 大屏手柄输入测试

在 Aurora 大屏里打开 **设置 → 控制器 → 测试输入**，选择要测试的设备。只有启动器在前台且没有游戏运行时可用。设备只提供元数据时会标出无权限。插拔后如果设备列表尚未更新，可以选“刷新控制器”。

| 画面 | 读数含义 |
| --- | --- |
| 左右摇杆 | 空心圆是后端提供的归一化坐标，实心点是 Aurora 应用圆形死区后的坐标。X 向右为正，Y 向上为正。中间阴影表示当前死区。 |
| LT 和 RT | 从左到右显示应用扳机阈值之前和之后的百分比。竖线表示设置中的阈值。 |
| 按键 | 按住时高亮，放开后保留圆点，退出时清除。进入测试时已按住的键要松开重按才计入。ABXY 按后端标准位置显示，游戏用的任天堂布局不修改测试读数。 |
| 运动 | 传感器启用且后端报告运动数据时显示三轴值。陀螺仪读数已应用当前灵敏度。P1 至 P4、TP 等标记对应后端可报告的按键，灰色只表示尚未收到按压。 |

短按返回键可以测试该键。长按 **B** 约 0.75 秒返回，开启大屏 A/B 互换后改成长按 **A**。也可按 Esc 或点右下角的返回按钮。测试中的手柄断开后，读数会清空，可以用另一只手柄返回。重连后需要重新选择。

## 实现和验证范围

- [测试页](../apps/desktop/src/bigpicture/settings/pad_test.rs)使用[既有输入服务](../crates/client/src/pads.rs)的快照。状态按采样更新，按键短按会保留标记。可见数值没有变化时无需定时重绘。关闭页面会释放订阅，不写入按键历史、死区、游戏映射或系统配置。
- [启动器输入隔离](../crates/client/src/pads/inspection.rs)在测试时保留连接数，暂停向大屏发送导航样本。关闭时，对每个手柄上仍按住的按钮、触控、摇杆和扳机分别等待松开或回中。摇杆漂移不会阻止返回，也不会封锁其他按键。Linux evdev/js 回退使用连接期间的编号，插拔其他设备导致的列表重排不再改变编号。
- [本地用例](../apps/desktop/src/bigpicture/settings/pad_test/tests.rs)使用合成输入。可在 Linux 开发构建中运行以下两组测试。

```sh
cargo test --locked -p client --lib -- pads::inspection:: pads::platform::fallback_identity_survives_reorder pads::tests::build_live_input
cargo test --locked -p aurora --bin aurora -- bigpicture::settings::pad_test::
```

这页用于辅助 [G07 至 G09 的验收](odin3-game-mode.zh-CN.md)。虚拟输入通过后，还需分别验证内置手柄、USB、蓝牙和双手柄，尤其是按住确认键或方向键退出、拔掉第一只手柄后用第二只继续操作、Guide 组合键、震动及各游戏实际收到的输入。后端呈现的逻辑设备可能与实体设备数量不同，测试页不合并设备，也不接管 InputPlumber。
