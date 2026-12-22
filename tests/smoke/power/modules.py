"""Extract the ARM Linux Image and only the drivers needed in this initramfs."""
import gzip
from pathlib import Path
import zlib

compressed = Path("alpine/boot/vmlinuz-virt").read_bytes()
assert compressed[4:8] == b"zimg" and compressed[24:28] == b"gzip"
start = int.from_bytes(compressed[8:12], "little")
kernel = zlib.decompress(compressed[start:], 31)
assert kernel[56:60] == b"ARMd"
Path("Image").write_bytes(kernel)
modules, = Path("alpine/lib/modules").iterdir()
deps = {}
for line in (modules / "modules.dep").read_text().splitlines():
    driver, requires = line.split(":")
    deps[driver] = requires.split()
selected = {}


def include(driver):
    for other in deps[driver]:
        include(other)
    selected[driver] = Path(driver).name.removesuffix(".gz")


for name in ("virtio_blk", "virtio-rng", "crc32c_generic", "ext4", "raid1", "vmw_vsock_virtio_transport"):
    path, = [p for p in deps if p.endswith("/" + name + ".ko.gz")]
    include(path)
with Path("guest/load").open("w") as script:
    for source, target in selected.items():
        Path("guest", target).write_bytes(gzip.decompress((modules / source).read_bytes()))
        script.write(f"insmod /{target}\n")
