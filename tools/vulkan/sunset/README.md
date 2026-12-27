Preset 4 is the exact reviewed custom Prism Bounce sunset fragment shader. It preserves the original Prism game model and controls, with a custom warm palette.

Run the following from the hardware checkout

    python3 tools/vulkan/custom/author.py validate tools/vulkan/sunset/scene.frag --out build/vulkan-sunset/reviewed
    python3 tools/vulkan/sunset/capture.py
    python3 tools/vulkan/sunset/seed_diff.py

The capture builds a private offline Mesa recorder and records zero, sentinel and real game push data. It proves all three command/BO images differ only in the same reviewed 64-byte push block. Captured shader instructions are new, while the command format, image dimensions and limited ABI remain fixed. Existing Neon, Prism and Moon Lander fixtures are read as references and never rewritten.

The resulting fixture is build/vulkan-sunset/sunset-prism/game.fixed, 24,088 bytes, SHA-256 0483e32e8d874fcfb6f6a19910d028a469c50d6b360860c16739f3b2d2de4ae8. Metadata is adjacent game.json. The fixed push range is 0xf2ca82a0 through 0xf2ca82e0, sixteen words. The primary IB is at 0xf2ca0000 with 992 bytes, and the RGBA8 readback is 0xf2c58000 with 294,912 bytes and pitch 768.

Compared with the original Prism fixture, changed seed words are confined to the pipeline_suballoc BO and draw cs BO. The first has 682 changed words bounded by 0xf1100fe0 through 0xf1102c4c; the second has 17 bounded by 0xf2ca43c4 through 0xf2ca4524. These are bounding ranges, not permission to alter arbitrary bytes within them. The fixed fixture and all zero-filled gaps remain matched exactly.

The compiled A610 vertex shader is 128 bytes and fragment shader 6,144 bytes. Source SPIR-V fragment hash is c67a0e01cdc8e88da67502c88f00d7d66ab4d807b411c3a745b00e1bb67909c7, matching the reviewed Mac preview. Any shader edit requires fresh review, capture and validation.

[Shader Games](../games/README.md) plays it on the phone. The C client that did so before, with a full Turnip driver in it, is gone: it was a Linux program.

The developer image now includes this exact program as preset 4. Two test packages ran the shader on a G Play after in-place updates. See the [phone trial](../../../docs/vulkan/phone-games.md) for measurements and remaining limits. The public OS is unchanged.
