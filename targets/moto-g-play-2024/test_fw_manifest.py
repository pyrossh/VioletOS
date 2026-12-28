"""Host unit tests for Fogona FGFW1 manifest builder and FGZ4 LZ4 stream packing."""
from pathlib import Path
import hashlib
import io
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zlib

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

sys.path.insert(0, str(HERE.parents[1] / "tools"))
import fw_manifest
import modem_firmware
from run_unit_tests import resolve_rustc

# The loader's own code, on files instead of a phone.
LOADER = r'''
#![allow(dead_code)]
#[path = "@HERE@/loader/ext4.rs"] mod ext4;
#[path = "@HERE@/loader/firmware.rs"] mod firmware;
#[path = "@HERE@/../../services/storage/journal.rs"] mod journal;
#[path = "@HERE@/loader/ipa.rs"] mod ipa;
#[path = "@HERE@/loader/lz4.rs"] mod lz4;
#[path = "@HERE@/loader/partitions.rs"] mod partitions;
#[path = "@HERE@/../../services/storage/sha256.rs"] mod sha256;
use firmware::{load, Processor, Wanted, AUDIO, MODEM};
use std::fs::{read, write};
struct Phone { table: Vec<u8>, part: Vec<u8>, first: usize }
impl partitions::Disk for Phone {
    fn blocks(&mut self, unit: u32, first: u32, count: u32) -> Option<&[u8]> {
        let (from, to) = (first as usize * 4096, (first + count) as usize * 4096);
        let part = self.first * 4096;
        if unit != 3 { None } else if from < part { self.table.get(from..to) } else { self.part.get(from - part..to - part) }
    }
}
impl firmware::Board for Phone {
    fn log(&mut self, _: &str, _: u64) {}
    fn prepare(&mut self, _: &Processor, _: &[u8], _: u32) -> bool { true }
}
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file = |i: usize| read(&args[i]).unwrap();
    if args.len() == 2 {
        let packed = file(0);
        let mut whole = vec![0; lz4::size(&packed).unwrap()];
        assert_eq!(lz4::unpack(&packed, &mut whole), Some(whole.len()));
        return write(&args[1], whole).unwrap();
    }
    let mut phone = Phone { table: file(0), part: file(1), first: args[2].parse().unwrap() };
    let manifest = file(3);
    let mut memory = [0x80_0000, (MODEM.end - MODEM.base) as usize, (AUDIO.end - AUDIO.base) as usize, 0x600_0000].map(|n| vec![0u8; n]);
    let [wifi, modem, audio, stage] = &mut memory;
    let partitions = partitions::Partitions::read(&mut phone);
    let wanted = Wanted { manifest: &manifest, stamp: &[], wifi: Some(wifi), modem: Some(modem), audio: Some(audio), ipa: None, stage };
    let loaded = load(&mut phone, &partitions, wanted).0.unwrap_or_else(|fault| panic!("{}", fault as i64));
    memory[0].truncate(loaded.wifi as usize);
    args[4..].iter().zip(&memory).for_each(|(to, from)| write(to, from).unwrap());
    println!("{}", loaded.entry.unwrap());
}
'''


def loader(folder: Path) -> Path:
    source, program = folder / "loader.rs", folder / "loader"
    source.write_text(LOADER.replace("@HERE@", str(HERE)))
    subprocess.run([resolve_rustc(), "--edition=2021", "-O", str(source), "-o", str(program)], check=True)
    return program


def _make_elf_mdt(base: int, mdt_len: int, segs: list[tuple[int, bytes]], seed: int) -> tuple[bytes, bytes, bytes]:
    ph_cnt = 2 + len(segs)
    raw = bytearray([((i * 17 + seed) & 0xFF) for i in range(mdt_len)])
    raw[0:8] = b"\x7fELF\x01\x01\x01\x00"
    struct.pack_into("<H", raw, 18, 164)
    struct.pack_into("<I", raw, 28, 52)
    struct.pack_into("<HH", raw, 42, 32, ph_cnt)
    b00_len = 512
    b01_len = mdt_len - b00_len
    struct.pack_into("<8I", raw, 52, 0, 0, 0, 0, b00_len, 0, 0, 0)
    struct.pack_into("<8I", raw, 84, 0, 0, 0, 0, b01_len, 0, 0x02200000, 0)
    for idx, (pa, payload) in enumerate(segs):
        struct.pack_into("<8I", raw, 52 + (2 + idx) * 32,
                         1, 0, 0, pa, len(payload), len(payload) + 0x1000, (1 << 27) | 5, 0x1000)
    mdt = bytes(raw)
    return mdt, mdt[:b00_len], mdt[b00_len:]


def _write_dsp_tar(path: Path, kind: str, base: int, mdt_len: int, segs: list[tuple[int, bytes]], seed: int, extra=()):
    mdt, b00, b01 = _make_elf_mdt(base, mdt_len, segs, seed)
    items = [(f"{kind}.mdt", mdt), (f"{kind}.b00", b00), (f"{kind}.b01", b01)]
    for idx, (_, payload) in enumerate(segs):
        items.append((f"{kind}.b{2 + idx:02d}", payload))
    items.extend(extra)
    with tarfile.open(path, "w") as tf:
        for name, data in items:
            ti = tarfile.TarInfo(name=name)
            ti.size = len(data)
            tf.addfile(ti, io.BytesIO(data))
    return mdt


class TestFwManifest(unittest.TestCase):
    def test_pinned_retus_entries(self):
        self.assertGreaterEqual(len(fw_manifest.PINNED_BUILDS), 2)
        labels = [e.label for e in fw_manifest.PINNED_BUILDS]
        self.assertEqual(labels, ["retus-14", "retus-21"])
        for entry in fw_manifest.PINNED_BUILDS:
            self.assertEqual(len(bytes.fromhex(entry.modem_mdt_sha256)), 32)
            self.assertEqual(len(bytes.fromhex(entry.modem_sha256)), 32)
            self.assertEqual(len(bytes.fromhex(entry.adsp_mdt_sha256)), 32)
            self.assertEqual(len(bytes.fromhex(entry.adsp_sha256)), 32)
            self.assertEqual(len(bytes.fromhex(entry.wlanmdsp_sha256)), 32)
            self.assertGreater(entry.wlanmdsp_size, 3_000_000)

        blob = fw_manifest.build_manifest()
        magic, ver, count, flags = struct.unpack_from("<4I", blob, 0)
        self.assertEqual((magic, ver, count, flags), (fw_manifest.FG_FW_MANIFEST_MAGIC, 1, 2, 0))
        self.assertEqual(len(blob), 16 + 2 * 184)

    def test_strict_empty_rejected_and_allow_any_flag(self):
        with self.assertRaises(ValueError):
            fw_manifest.pack_manifest([], allow_any_signed=False)
        blob = fw_manifest.pack_manifest([], allow_any_signed=True)
        self.assertEqual(struct.unpack("<4I", blob), (fw_manifest.FG_FW_MANIFEST_MAGIC, 1, 0, 1))

    def test_entry_from_tars_and_dedup(self):
        with tempfile.TemporaryDirectory() as tmp:
            td = Path(tmp)
            wlan_tar = td / "wlan.tar"
            adsp_tar = td / "adsp.tar"
            wlanmdsp = b"\x7fELF" + b"\xab" * 4096
            _write_dsp_tar(wlan_tar, "modem", modem_firmware.MODEM_BASE, 9100,
                           [(modem_firmware.MODEM_BASE + 0x20000, b"HI" * 512),
                            (modem_firmware.MODEM_BASE, b"LO" * 512)],
                           seed=3, extra=[("wlanmdsp.mbn", wlanmdsp)])
            _write_dsp_tar(adsp_tar, "adsp", 0x53800000, 9580,
                           [(0x53800000, b"AD" * 1024)], seed=7)

            e = fw_manifest.entry_from_tars(wlan_tar, adsp_tar, label="synth")
            self.assertEqual(e.wlanmdsp_size, len(wlanmdsp))
            self.assertEqual(e.wlanmdsp_sha256, hashlib.sha256(wlanmdsp).hexdigest())

            merged = fw_manifest.merge_entries(fw_manifest.PINNED_BUILDS, [e, e])
            self.assertEqual(len(merged), 3)
            blob = fw_manifest.build_manifest(wlan_tar, adsp_tar)
            self.assertEqual(len(blob), 16 + 3 * 184)

            # Corrupt modem.b00 relative to modem.mdt -> must reject.
            bad_tar = td / "bad.tar"
            with tarfile.open(wlan_tar) as src, tarfile.open(bad_tar, "w") as dst:
                for m in src.getmembers():
                    data = src.extractfile(m).read()
                    if m.name == "modem.b00":
                        data = bytes([data[0] ^ 1]) + data[1:]
                    ti = tarfile.TarInfo(m.name)
                    ti.size = len(data)
                    dst.addfile(ti, io.BytesIO(data))
            with self.assertRaises(ValueError):
                fw_manifest.entry_from_tars(bad_tar, adsp_tar)

    def test_the_loader_unpacks_what_is_packed_here(self):
        with tempfile.TemporaryDirectory() as tmp:
            td = Path(tmp)
            exe = loader(td)

            incompressible = hashlib.sha512(b"seed").digest() * 2500  # pseudo-random > 1 chunk
            # Deterministic LCG noise so chunk > 65536 bytes stays truly incompressible.
            noise = bytearray(70000)
            x = 0x12345678
            for i in range(len(noise)):
                x = (x * 1664525 + 1013904223) & 0xFFFFFFFF
                noise[i] = (x >> 24) & 0xFF
            samples = [
                b"A",
                b"Hello Fogona! " * 600,
                bytes(range(256)) * 400,
                bytes(noise) + (b"\x00\x11\x22\x33" * 5000) + incompressible[:333],
            ]
            for idx, raw in enumerate(samples):
                comp = fw_manifest.fgz4_compress(raw, chunk_size=32768)
                in_p = td / f"sample_{idx}.fgz4"
                out_p = td / f"sample_{idx}.raw"
                in_p.write_bytes(comp)
                subprocess.run([str(exe), str(in_p), str(out_p)], check=True)
                self.assertEqual(out_p.read_bytes(), raw)

    def test_optional_local_retus14_cache_dedup(self):
        cache = HERE.parents[1] / "build/moto-fogona"
        wlan_tar = cache / "wlan-firmware.tar"
        adsp_tar = cache / "audio-dsp.tar"
        if not (wlan_tar.is_file() and adsp_tar.is_file()):
            self.skipTest("local RETUS -14 firmware cache not present")
        blob = fw_manifest.build_manifest(wlan_tar, adsp_tar)
        # Active -14 TAR matches PINNED_BUILDS[0], so dedup preserves exactly 2 entries.
        self.assertEqual(len(blob), 16 + 2 * 184)

    def test_the_loader_takes_the_real_retus14_from_a_partition(self):
        cache = HERE.parents[1] / "build/moto-fogona"
        wlan_tar = cache / "wlan-firmware.tar"
        adsp_tar = cache / "audio-dsp.tar"
        if not (wlan_tar.is_file() and adsp_tar.is_file()):
            self.skipTest("local RETUS -14 firmware cache not present")
        self.load_from_a_partition(wlan_tar, adsp_tar, fw_manifest.build_manifest(), 0)

    def test_the_loader_takes_made_up_firmware_from_a_partition(self):
        with tempfile.TemporaryDirectory() as tmp:
            wlan_tar, adsp_tar = Path(tmp) / "wlan.tar", Path(tmp) / "adsp.tar"
            wifi, _, _ = _make_elf_mdt(0, 9000, [(0, b"")], seed=5)
            _write_dsp_tar(wlan_tar, "modem", modem_firmware.MODEM_BASE, 9100,
                           [(modem_firmware.MODEM_BASE + 0x20000, b"HI" * 5120),
                            (modem_firmware.MODEM_BASE, b"LO" * 512)],
                           seed=3, extra=[("wlanmdsp.mbn", wifi)])
            _write_dsp_tar(adsp_tar, "adsp", 0x53800000, 9580,
                           [(0x53800000, b"AD" * 1024)], seed=7)
            self.load_from_a_partition(wlan_tar, adsp_tar, fw_manifest.build_manifest(wlan_tar, adsp_tar), 2)

    def load_from_a_partition(self, wlan_tar, adsp_tar, manifest, entry):
        files: dict[str, bytes] = {}
        for tp in (wlan_tar, adsp_tar):
            with tarfile.open(tp) as tf:
                for m in tf.getmembers():
                    if m.isfile():
                        files[Path(m.name).name] = tf.extractfile(m).read()

        img_names = [k for k in sorted(files) if k == "wlanmdsp.mbn" or k.startswith(("modem.", "adsp."))]
        blk_sz = 4096
        total_data_blks = sum((len(files[n]) + blk_sz - 1) // blk_sz for n in img_names)
        # Minimal 2-block-group or single-group ext4 image (blocks_per_group = part_blks when <= 32768).
        part_blks = total_data_blks + 64
        part = bytearray(part_blks * blk_sz)
        # Layout: blk 0=sb(@1024), blk 1=GDT, blk 2..5=itable (128 inodes * 128B), blk 6=root, blk 7=/image, blk 8+=data.
        struct.pack_into("<6I", part, 1024, 128, part_blks, 0, 0, 0, 0)
        struct.pack_into("<I", part, 1024 + 0x18, 2)  # log_block_size -> 4096
        struct.pack_into("<III", part, 1024 + 0x20, part_blks, part_blks, 128)
        struct.pack_into("<I", part, 1024 + 0x4C, 1)
        struct.pack_into("<H", part, 1024 + 0x38, 0xEF53)
        struct.pack_into("<H", part, 1024 + 0x58, 128)
        struct.pack_into("<I", part, 1024 + 0x60, 0x2C2)
        struct.pack_into("<H", part, 1024 + 0xFE, 64)
        struct.pack_into("<I", part, blk_sz + 8, 2)  # GDT[0] itable=2

        def write_dir_inode(ino: int, data_blk: int):
            off = 2 * blk_sz + (ino - 1) * 128
            struct.pack_into("<HHI", part, off, 0x41ED, 0, blk_sz)
            struct.pack_into("<I", part, off + 0x20, 0x80000)
            struct.pack_into("<HHHHI", part, off + 0x28, 0xF30A, 1, 4, 0, 0)
            struct.pack_into("<IHHI", part, off + 0x34, 0, 1, 0, data_blk)

        write_dir_inode(2, 6)
        write_dir_inode(11, 7)
        # root dir: ., .., image(11)
        struct.pack_into("<IHBB", part, 6 * blk_sz, 2, 12, 1, 2)
        part[6 * blk_sz + 8:6 * blk_sz + 9] = b"."
        struct.pack_into("<IHBB", part, 6 * blk_sz + 12, 2, 12, 2, 2)
        part[6 * blk_sz + 20:6 * blk_sz + 22] = b".."
        struct.pack_into("<IHBB", part, 6 * blk_sz + 24, 11, blk_sz - 24, 5, 2)
        part[6 * blk_sz + 32:6 * blk_sz + 37] = b"image"

        # /image dir + files
        pos = 7 * blk_sz
        struct.pack_into("<IHBB", part, pos, 11, 12, 1, 2); part[pos + 8:pos + 9] = b"."
        pos += 12
        struct.pack_into("<IHBB", part, pos, 2, 12, 2, 2); part[pos + 8:pos + 10] = b".."
        pos += 12
        next_blk = 8
        for idx, name in enumerate(img_names):
            ino = 12 + idx
            data = files[name]
            nblks = max(1, (len(data) + blk_sz - 1) // blk_sz)
            part[next_blk * blk_sz:next_blk * blk_sz + len(data)] = data
            ioff = 2 * blk_sz + (ino - 1) * 128
            struct.pack_into("<HHI", part, ioff, 0x81A4, 0, len(data))
            struct.pack_into("<I", part, ioff + 0x20, 0x80000)
            struct.pack_into("<HHHHI", part, ioff + 0x28, 0xF30A, 1, 4, 0, 0)
            struct.pack_into("<IHHI", part, ioff + 0x34, 0, nblks, 0, next_blk)
            next_blk += nblks

            nb = name.encode("ascii")
            rec_len = ((8 + len(nb) + 3) & ~3) if idx + 1 < len(img_names) else (7 * blk_sz + blk_sz - pos)
            struct.pack_into("<IHBB", part, pos, ino, rec_len, len(nb), 1)
            part[pos + 8:pos + 8 + len(nb)] = nb
            pos += rec_len

        with tempfile.TemporaryDirectory() as tmp:
            td = Path(tmp)
            exe = loader(td)

            # Build minimal 6-block LUN 3 GPT header + table
            gpt = bytearray(6 * blk_sz)
            part_first = 40
            part_last = part_first + part_blks - 1
            tbl_off = 2 * blk_sz
            struct.pack_into("<16s16sQQQ", gpt, tbl_off, b"\x01" * 16, b"\x02" * 16, part_first, part_last, 0)
            for i, ch in enumerate("modem_a"):
                gpt[tbl_off + 56 + 2 * i] = ord(ch)
            struct.pack_into("<16s16sQQQ", gpt, tbl_off + 128, b"\x03" * 16, b"\x04" * 16, part_last + 1, part_last + 100, (0x7F << 48))
            for i, ch in enumerate("boot_a"):
                gpt[tbl_off + 128 + 56 + 2 * i] = ord(ch)
            ecrc = zlib.crc32(gpt[tbl_off:tbl_off + 256]) & 0xFFFFFFFF
            hdr_off = blk_sz
            struct.pack_into("<8sIIIIQQQQ16sQIII", gpt, hdr_off,
                             b"EFI PART", 0x00010000, 92, 0, 0, 1, part_last + 200, 34, part_last + 100,
                             b"\x05" * 16, 2, 2, 128, ecrc)
            hcrc = zlib.crc32(gpt[hdr_off:hdr_off + 92]) & 0xFFFFFFFF
            struct.pack_into("<I", gpt, hdr_off + 16, hcrc)

            gpt_p = td / "gpt.bin"
            part_p = td / "part.bin"
            man_p = td / "manifest.bin"
            wlan_p = td / "wlan.out"
            modem_p = td / "modem.out"
            adsp_p = td / "adsp.out"
            gpt_p.write_bytes(bytes(gpt))
            part_p.write_bytes(bytes(part))
            man_p.write_bytes(manifest)

            proc = subprocess.run(
                [str(exe), str(gpt_p), str(part_p), str(part_first), str(man_p), str(wlan_p), str(modem_p), str(adsp_p)],
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertEqual(int(proc.stdout), entry)
            self.assertEqual(wlan_p.read_bytes(), files["wlanmdsp.mbn"])

            # Verify staged DRAM segments match modem_firmware.pack() output bit-for-bit!
            packed_modem = td / "modem.bin"
            packed_adsp = td / "adsp.bin"
            modem_firmware.pack(wlan_tar, packed_modem, audio=False)
            modem_firmware.pack(adsp_tar, packed_adsp, audio=True)
            modem_out = modem_p.read_bytes()
            adsp_out = adsp_p.read_bytes()
            for packed_bytes, dst_buf, base in (
                (packed_modem.read_bytes(), modem_out, modem_firmware.MODEM_BASE),
                (packed_adsp.read_bytes(), adsp_out, 0x53800000),
            ):
                _, cnt, _, _ = struct.unpack_from("<4sIII", packed_bytes, 0)
                for i in range(cnt):
                    pa, mem, off, flen = struct.unpack_from("<4I", packed_bytes, 16 + 16 * i)
                    rel = pa - base
                    self.assertEqual(dst_buf[rel:rel + flen], packed_bytes[off:off + flen])
                    self.assertEqual(dst_buf[rel + flen:rel + mem], b"\x00" * (mem - flen))


if __name__ == "__main__":
    unittest.main()
