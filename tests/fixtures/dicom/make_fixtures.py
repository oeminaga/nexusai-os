#!/usr/bin/env python3
"""Regenerate the compressed DICOM fixtures for tests/dicom_file_tests.rs.

The kernel's RLE and lossless-JPEG decoders (src/kernel/dicom_file.rs) are
checked against files written by an INDEPENDENT implementation: pydicom
builds the native object and GDCM transcodes it.  Each `<name>.<ts>.dcm` has
a `<name>.raw` next to it holding the samples the decoder must return
(`DecodedImage::pixels` form: 8-bit gray, 16-bit little endian gray, or
interleaved RGB).

Needs:  pip install pydicom python-gdcm numpy
Run:    python3 tests/fixtures/dicom/make_fixtures.py
Synthetic pictures only; no patient data.
"""
import os
import sys

import gdcm
import numpy as np
from pydicom.dataset import Dataset, FileDataset, FileMetaDataset
from pydicom.uid import ExplicitVRLittleEndian, SecondaryCaptureImageStorage

HERE = os.path.dirname(os.path.abspath(__file__))
W, H = 24, 17  # even sample count: GDCM's RLE encoder refuses a padded frame

SYNTAXES = {
    "rle": gdcm.TransferSyntax.RLELossless,
    "jll": gdcm.TransferSyntax.JPEGLosslessProcess14,
    "jsv1": gdcm.TransferSyntax.JPEGLosslessProcess14_1,
}


def picture(kind):
    rng = np.random.default_rng(20261213)
    y, x = np.mgrid[0:H, 0:W]
    if kind == "gray8":
        a = (x * 9 + y * 5) % 256
        a[4:9, 3:12] = rng.integers(0, 256, (5, 9))
        a[12:, :] = 200  # long runs
        return a.astype(np.uint8)
    if kind == "gray16":
        a = (x * 150 + y * 97) % 4096
        a[2:8, 5:15] = rng.integers(0, 4096, (6, 10))
        a[13:, :] = 4095
        return a.astype(np.uint16)
    a = np.zeros((H, W, 3), np.uint8)
    a[..., 0] = (x * 11) % 256
    a[..., 1] = (y * 15) % 256
    a[..., 2] = rng.integers(0, 256, (H, W))
    a[10:, :, :] = (10, 200, 77)
    return a


def native(kind, path):
    px = picture(kind)
    meta = FileMetaDataset()
    meta.MediaStorageSOPClassUID = SecondaryCaptureImageStorage
    meta.MediaStorageSOPInstanceUID = "1.2.826.0.1.3680043.8.498.1." + str(len(kind))
    meta.TransferSyntaxUID = ExplicitVRLittleEndian
    ds = FileDataset(path, Dataset(), file_meta=meta, preamble=b"\0" * 128)
    ds.SOPClassUID = meta.MediaStorageSOPClassUID
    ds.SOPInstanceUID = meta.MediaStorageSOPInstanceUID
    ds.StudyInstanceUID = "1.2.826.0.1.3680043.8.498.2"
    ds.SeriesInstanceUID = "1.2.826.0.1.3680043.8.498.3"
    ds.Modality = "OT"
    ds.PatientName = "FIXTURE^SYNTHETIC"
    ds.PatientID = "FIXTURE"
    ds.Rows, ds.Columns = H, W
    ds.PixelRepresentation = 0
    if kind == "rgb8":
        ds.SamplesPerPixel = 3
        ds.PhotometricInterpretation = "RGB"
        ds.PlanarConfiguration = 0
        ds.BitsAllocated = ds.BitsStored = 8
        ds.HighBit = 7
    else:
        ds.SamplesPerPixel = 1
        ds.PhotometricInterpretation = "MONOCHROME2"
        ds.BitsAllocated = 8 if kind == "gray8" else 16
        ds.BitsStored = 8 if kind == "gray8" else 12
        ds.HighBit = ds.BitsStored - 1
    ds.PixelData = px.tobytes()
    if len(ds.PixelData) & 1:
        ds.PixelData += b"\0"
    ds.save_as(path, enforce_file_format=True)
    return px


def transcode(src, dst, ts):
    r = gdcm.ImageReader()
    r.SetFileName(src)
    assert r.Read(), src
    ch = gdcm.ImageChangeTransferSyntax()
    ch.SetTransferSyntax(gdcm.TransferSyntax(ts))
    ch.SetInput(r.GetImage())
    assert ch.Change(), dst
    w = gdcm.ImageWriter()
    w.SetFileName(dst)
    w.SetFile(r.GetFile())
    w.SetImage(ch.GetOutput())
    assert w.Write(), dst


def main():
    tmp = os.path.join(HERE, "_native.dcm")
    for kind in ("gray8", "gray16", "rgb8"):
        px = native(kind, tmp)
        with open(os.path.join(HERE, kind + ".raw"), "wb") as f:
            f.write(px.astype("<u2" if kind == "gray16" else np.uint8).tobytes())
        for name, ts in SYNTAXES.items():
            out = os.path.join(HERE, f"{kind}.{name}.dcm")
            transcode(tmp, out, ts)
            # GDCM reads its own output back to the same samples.
            r = gdcm.ImageReader()
            r.SetFileName(out)
            assert r.Read()
            back = r.GetImage().GetBuffer().encode("utf-8", "surrogateescape")
            assert back[: px.nbytes] == px.tobytes(), out
            print(f"{os.path.basename(out)}  {os.path.getsize(out)} bytes")
    os.remove(tmp)
    return 0


if __name__ == "__main__":
    sys.exit(main())
