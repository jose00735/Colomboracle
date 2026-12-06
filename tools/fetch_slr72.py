"""Fetch selected utterances from OpenSLR SLR72 (Colombian Spanish, female) without
downloading the whole 800 MB zip, using HTTP Range requests.

Usage:
  python -I tools/fetch_slr72.py previews <out_dir> <line_index.tsv> [per_speaker]
  python -I tools/fetch_slr72.py speaker  <out_dir> <line_index.tsv> <speaker_id>

Dataset: Google, "Crowdsourced high-quality Colombian Spanish speech data set",
CC BY-SA 4.0. https://www.openslr.org/72/
"""
import io
import sys
import zipfile
import urllib.request
from collections import defaultdict
from pathlib import Path

URL = "https://openslr.elda.org/resources/72/es_co_female.zip"
UA = {"User-Agent": "colomboracle-fetch/0.1"}


class HttpRangeFile(io.RawIOBase):
    def __init__(self, url):
        self.url, self.pos = url, 0
        req = urllib.request.Request(url, method="HEAD", headers=UA)
        with urllib.request.urlopen(req) as r:
            self.size = int(r.headers["Content-Length"])

    def seekable(self):
        return True

    def readable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, off, whence=0):
        self.pos = {0: off, 1: self.pos + off, 2: self.size + off}[whence]
        return self.pos

    def readinto(self, b):
        n = min(len(b), self.size - self.pos)
        if n <= 0:
            return 0
        hdr = dict(UA, Range=f"bytes={self.pos}-{self.pos + n - 1}")
        with urllib.request.urlopen(urllib.request.Request(self.url, headers=hdr)) as r:
            data = r.read()
        b[: len(data)] = data
        self.pos += len(data)
        return len(data)


def load_index(tsv):
    rows = {}
    for line in Path(tsv).read_text(encoding="utf-8").splitlines():
        fid, text = line.split("\t", 1)
        rows[fid] = text.strip()
    return rows


def open_zip():
    raw = io.BufferedReader(HttpRangeFile(URL), buffer_size=1 << 20)
    return zipfile.ZipFile(raw)


def extract(zf, names_by_stem, stems, out_dir):
    out_dir.mkdir(parents=True, exist_ok=True)
    for stem in stems:
        dst = out_dir / f"{stem}.wav"
        if dst.exists():
            continue
        dst.write_bytes(zf.read(names_by_stem[stem]))
        print("got", dst.name, flush=True)


def main():
    mode, out_dir, tsv = sys.argv[1], Path(sys.argv[2]), sys.argv[3]
    index = load_index(tsv)
    zf = open_zip()
    names_by_stem = {Path(n).stem: n for n in zf.namelist() if n.endswith(".wav")}
    if mode == "previews":
        per = int(sys.argv[4]) if len(sys.argv) > 4 else 3
        by_spk = defaultdict(list)
        for fid, text in index.items():
            if fid in names_by_stem:
                by_spk["_".join(fid.split("_")[:2])].append((fid, text))
        for spk, items in sorted(by_spk.items()):
            # prefer medium-long sentences: more natural prosody for a preview
            items.sort(key=lambda x: -len(x[1]))
            pick = [fid for fid, t in items if 60 <= len(t) <= 140][:per] or [i[0] for i in items[:per]]
            extract(zf, names_by_stem, pick, out_dir / spk)
    elif mode == "speaker":
        spk = sys.argv[4]
        stems = [s for s in names_by_stem if s.startswith(spk + "_")]
        extract(zf, names_by_stem, stems, out_dir / spk)
    else:
        sys.exit("mode must be previews or speaker")


if __name__ == "__main__":
    main()
