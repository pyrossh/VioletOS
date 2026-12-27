# Shader Games

The games of the Vulkan experiment as a native Rust app: [shadergames](shadergames). Nothing here is part of the system; an image has it only when it is asked for:

```sh
VIOLET_OPEN_EXTRA_APPS=$PWD/tools/vulkan/games python3 tools/build_sel4.py qemu
```

| Game | Rules | The image's own program | Shader |
| --- | --- | --- | --- |
| Neon Run | `Runner` | 1 | [play/scene.frag](../play/scene.frag) |
| Tide Run | `Runner` | | [tide-run](../app-shader/examples/tide-run/scene.frag) |
| Prism Bounce | `Bounce` | 2 | [sunset/scene.frag](../sunset/scene.frag) with the original colours |
| Sunset Prism | `Bounce` | 4 | [sunset/scene.frag](../sunset/scene.frag) |
| Aurora Bounce | `Bounce` | | [prism-aurora](../app-shader/examples/prism-aurora/scene.frag) |
| Lacuna Lander | `Lander` | | [moon-lacuna](../app-shader/examples/moon-lacuna/scene.frag) |
| Eclipse Lander | `Lander` | | [moon-eclipse](../app-shader/examples/moon-eclipse/scene.frag) |

- `games.rs` has the rules. A game hands its picture twelve numbers and knows nothing of how it is drawn.
- `scenes.rs` has the pictures for a processor, each a Rust version of the shader above. `paint.rs` draws them at 192 x 384, or smaller where the phone cannot keep up, and enlarges them.
- `client.rs` shows a game. It asks the GPU service for the game's program (`violet::gpu::Gpu::play`) and draws on the processor if the phone has no GPU, no such program, or does not trust it. The programs 1 to 4 are only in a Moto G Play image built with `VIOLET_TURNIP_PLAY=1`.

The rules answer the same numbers, bit for bit, as the C games they replace: compared over 11.7 million steps on a Mac. All seven games were played in QEMU, on the processor. **The GPU's side has not run on a phone since the games are in Rust.**

An app that is one game, with a shader of its own, is built by [app-client](../app-client/README.md) on the same crate. The Mac's tools, which are C, call the rules through [game_rules.py](../game_rules.py).

The lander's rules are adapted from wonderdawg's MIT-licensed VioletOS Moon Lander ([licence](shadergames/LICENSE-MOON-LANDER)).
