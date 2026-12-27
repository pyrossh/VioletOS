# A shader game as an app

```sh
python3 tools/vulkan/app-client/build.py /absolute/app-source --output /absolute/fresh-output
```

The source folder has `game.rs` and `scene.frag`, and `app.txt` with a name if it should not be the folder's.

- `game.rs` has the rules: `pub fn game() -> impl shader_games::games::Game`. That trait ([games.rs](../games/shadergames/src/games.rs)) is five functions: start again, take a step, answer the picture's twelve numbers, the score, and whether the game is over. More `.rs` files can lie beside it; `main.rs` is the builder's.
- `scene.frag` is one full-screen fragment shader. It gets sixteen floats: 192, 384, the seconds, zero, and the twelve numbers. It must pass the [shader checks](../app-shader/README.md).

The [examples](../app-shader/examples) have both files.

The builder copies the source, compiles and checks the shader, records it three times in the offline Mesa Turnip driver with fixed numbers (never with the game), signs the result with the developer key ([sign.py](../app-trust/sign.py)), and compiles a native Rust app of the [Shader Games](../games/README.md) client, the rules and the signed program. The output has the program, its VBDL bundle, `app.vks`, the shader's SPIR-V, the recording's record and `build.json`. The game is not run on the Mac, nothing is installed, and no secret is copied. The output folder must be new.

On the phone the app hands its program to the GPU service once per target (`violet::gpu::Gpu::load_program`) and then draws with pipeline 5. The image must pin the signing key's public half and be built with `VIOLET_TURNIP_PLAY=1`; the service refuses anything else, and the app then says that it needs the GPU.

`--tamper-signature` flips the last byte of the signed program, for a separate app (`vkbad…`) that the phone must refuse.

## Tests

`python3 tools/vulkan/test_builder_portability.py` runs the builder in a checkout with a stand-in for the recorder, the signer and Cargo; it is part of `make test-unit`. `python3 tools/vulkan/app-client/test_cli.py` needs the [offline Turnip build](../turnip-modern/README.md) and builds real apps.

Since the client is in Rust, no app built this way has run on a phone's GPU.
