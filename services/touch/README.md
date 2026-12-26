# Touch service

The touch process turns hardware reports into finger coordinates for the UI. The [current driver](../../services/touch/touch.rs) handles controller initialization, firmware upload and contact decoding. Only Display asks it where the finger is (and, on a phone, reads its report ring): Display routes the open apps' touches, and tells Runtime's touch worker of a finger on a built-in screen ([compositor](../../system/compositor/README.md)). QEMU apps subscribe to those contact events through Runtime. Run `make test-emulator` to exercise normal input and transfer failures.
