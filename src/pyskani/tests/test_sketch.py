import gzip
import os
import tempfile
import unittest

import pyskani
from . import fasta

# TODO: Update to use `pkg-resources`
DATA_FOLDER = os.path.realpath(os.path.join(__file__, os.pardir))


@unittest.skipUnless(os.path.exists(DATA_FOLDER), "missing data folder")
class TestSketch(unittest.TestCase):

    # parameters all different from the defaults
    MISMATCHES = [
        {"compression": 200},
        {"marker_compression": 2000},
        {"k": 14},
    ]

    @staticmethod
    def load(filename):
        with gzip.open(os.path.join(DATA_FOLDER, f"{filename}.gz"), mode="rt") as f:
            return next(fasta.parse(f)).seq.encode("ascii")

    @classmethod
    def setUpClass(cls):
        cls.ec590 = cls.load("e.coli-EC590.fasta")
        cls.k12 = cls.load("e.coli-K12.fasta")
        cls.db = pyskani.Database()
        cls.db.sketch("EC590", cls.ec590)
        cls.ref = pyskani.Sketch.from_sequences("EC590", cls.ec590)
        cls.query = pyskani.Sketch.from_sequences("K12", cls.k12)
        # smaller sketch for checking serialization errors
        cls.small = pyskani.Sketch.from_sequences("small", cls.k12[:100000])

    def assertHitsEqual(self, hits1, hits2):
        def key(hit):
            return (
                hit.reference_name,
                hit.query_name,
                hit.identity,
                hit.reference_fraction,
                hit.query_fraction,
            )
        self.assertEqual(sorted(map(key, hits1)), sorted(map(key, hits2)))

    def test_from_sequences(self):
        self.assertIsInstance(self.query, pyskani.Sketch)
        self.assertEqual(self.query.name, "K12")
        self.assertFalse(self.query.amino_acid)

    def test_invalid_parameters(self):
        for params in ({"k": 0}, {"k": 17}, {"compression": 0}, {"marker_compression": 0}):
            with self.subTest(**params):
                with self.assertRaises(ValueError):
                    pyskani.Sketch.from_sequences("small", self.k12[:100000], **params)

    def test_invalid_reference_name(self):
        db = pyskani.Database()
        for name in ("", ".", "..", "../outside", "a/b", "a\0b"):
            with self.subTest(name=name):
                with self.assertRaises(ValueError):
                    db.add_sketch(pyskani.Sketch.from_sequences(name, self.k12[:100000]))
        self.assertEqual(db.query_sketch(self.small), [])

    def test_from_sequences_types(self):
        contig = self.k12[:100000]
        expected = self.db.query("small", contig)
        self.assertEqual(len(expected), 1)
        for ty in (bytes, bytearray, memoryview, lambda x: x.decode("ascii")):
            sketch = pyskani.Sketch.from_sequences("small", ty(contig))
            self.assertHitsEqual(self.db.query_sketch(sketch), expected)

    def test_query_sketch(self):
        hits = self.db.query_sketch(self.query)
        self.assertEqual(len(hits), 1)
        self.assertEqual(hits[0].query_name, "K12")
        self.assertEqual(hits[0].reference_name, "EC590")
        self.assertAlmostEqual(hits[0].reference_fraction, 0.9246, places=4)
        self.assertAlmostEqual(hits[0].query_fraction, 0.9189, places=4)
        self.assertAlmostEqual(hits[0].identity, 0.9939, places=4)
        self.assertHitsEqual(hits, self.db.query("K12", self.k12))

    def test_query_sketch_options(self):
        for options in (
            {"learned_ani": True},
            {"learned_ani": False},
            {"median": True},
            {"robust": True},
            {"cutoff": 0.9},
            {"cutoff": 0.9999},
            {"faster_small": True},
        ):
            with self.subTest(**options):
                self.assertHitsEqual(
                    self.db.query_sketch(self.query, **options),
                    self.db.query("K12", self.k12, **options),
                )

    def test_query_sketch_contigs(self):
        size = 500000
        contigs = [self.k12[i:i+size] for i in range(0, len(self.k12), size)]
        sketch = pyskani.Sketch.from_sequences("draft", *contigs)
        hits = self.db.query_sketch(sketch)
        self.assertEqual(len(hits), 1)
        self.assertHitsEqual(hits, self.db.query("draft", *contigs))

    def test_query_sketch_parameters(self):
        params = {"compression": 60, "marker_compression": 500, "k": 14}
        db = pyskani.Database(**params)
        db.sketch("EC590", self.ec590)
        query = pyskani.Sketch.from_sequences("K12", self.k12, **params)
        hits = db.query_sketch(query)
        self.assertEqual(len(hits), 1)
        self.assertHitsEqual(hits, db.query("K12", self.k12))

    def test_query_sketch_skani_database(self):
        for folder in ("db_v2", "db_legacy"):
            for method in (pyskani.Database.open, pyskani.Database.load):
                with self.subTest(folder=folder, method=method.__name__):
                    db = method(os.path.join(DATA_FOLDER, folder))
                    hits = db.query_sketch(self.query)
                    self.assertEqual(len(hits), 2)
                    self.assertHitsEqual(hits, db.query("K12", self.k12))

    def test_query_sketch_mismatch(self):
        for params in self.MISMATCHES:
            with self.subTest(**params):
                sketch = pyskani.Sketch.from_sequences(
                    "small", self.k12[:100000], **params
                )
                self.assertRaises(ValueError, self.db.query_sketch, sketch)

    def test_add_sketch(self):
        db = pyskani.Database()
        db.add_sketch(self.ref)
        hits = db.query("K12", self.k12)
        self.assertEqual(len(hits), 1)
        self.assertHitsEqual(hits, self.db.query("K12", self.k12))

    def test_add_sketch_mismatch(self):
        for params in self.MISMATCHES:
            with self.subTest(**params):
                sketch = pyskani.Sketch.from_sequences(
                    "small", self.k12[:100000], **params
                )
                db = pyskani.Database()
                self.assertRaises(ValueError, db.add_sketch, sketch)
                # the database should have been left untouched
                self.assertEqual(db.query_sketch(self.small), [])

    def test_add_sketch_persistence(self):
        expected = self.db.query("K12", self.k12)
        for params in (
            {"format": "separated"},
            {"format": "consolidated", "format_version": 0},
            {"format": "consolidated", "format_version": 1},
        ):
            with self.subTest(method="flush", **params):
                with tempfile.TemporaryDirectory() as tmpdir:
                    with pyskani.Database(tmpdir, **params) as db:
                        db.add_sketch(self.ref)
                        db.add_sketch(self.query)
                    for method in (pyskani.Database.open, pyskani.Database.load):
                        hits = method(tmpdir).query_sketch(self.query)
                        self.assertCountEqual([h.reference_name for h in hits], ["EC590", "K12"])
                        self.assertHitsEqual([h for h in hits if h.reference_name == "EC590"], expected)
            with self.subTest(method="save", **params):
                with tempfile.TemporaryDirectory() as tmpdir:
                    db = pyskani.Database()
                    db.add_sketch(self.ref)
                    db.save(tmpdir, **params)
                    for method in (pyskani.Database.open, pyskani.Database.load):
                        hits = method(tmpdir).query_sketch(self.query)
                        self.assertHitsEqual(hits, expected)

    def test_missing_seeds(self):
        for sketch in (
            pyskani.Sketch.from_sequences("short", b"ACGT"),
            pyskani.Sketch.from_sequences("markers", self.k12[:100000], seed=False),
        ):
            cached = pyskani.Sketch.from_bytes(sketch.to_bytes())
            with self.subTest(name=cached.name):
                self.assertRaises(ValueError, self.db.query_sketch, cached)
                self.assertRaises(ValueError, pyskani.Database().add_sketch, cached)

    def test_reuse(self):
        # use the same sketch as a query and as a reference, in several databases
        data = self.query.to_bytes()
        expected = self.db.query("K12", self.k12)
        for _ in range(2):
            db = pyskani.Database()
            db.add_sketch(self.ref)
            self.assertHitsEqual(db.query_sketch(self.query), expected)
            db.add_sketch(self.query)
            hits = db.query_sketch(self.query)
            self.assertEqual({hit.reference_name for hit in hits}, {"EC590", "K12"})
        self.assertHitsEqual(self.db.query_sketch(self.query), expected)
        # the sketch should not have been modified
        self.assertHitsEqual(
            self.db.query_sketch(pyskani.Sketch.from_bytes(data)),
            expected
        )

    def test_bytes_roundtrip(self):
        data = self.query.to_bytes()
        self.assertIsInstance(data, bytes)
        query = pyskani.Sketch.from_bytes(data)
        self.assertIsInstance(query, pyskani.Sketch)
        self.assertEqual(query.name, self.query.name)
        self.assertEqual(query.amino_acid, self.query.amino_acid)
        # check the deserialized sketches work as a query and as a reference
        db = pyskani.Database()
        db.add_sketch(pyskani.Sketch.from_bytes(self.ref.to_bytes()))
        hits = db.query_sketch(query)
        self.assertEqual(len(hits), 1)
        self.assertHitsEqual(hits, self.db.query("K12", self.k12))

    def test_bytes_roundtrip_parameters(self):
        # parameters should be preserved, and still be checked
        for params in self.MISMATCHES:
            with self.subTest(**params):
                sketch = pyskani.Sketch.from_bytes(
                    pyskani.Sketch.from_sequences(
                        "small", self.k12[:100000], **params
                    ).to_bytes()
                )
                self.assertRaises(ValueError, self.db.query_sketch, sketch)
                db = pyskani.Database(**params)
                db.add_sketch(sketch)
                self.assertEqual(len(db.query_sketch(sketch)), 1)

    def test_from_bytes_malformed(self):
        for data in (b"", b"\x00", b"not a sketch", b"\x00" * 256, b"\xff" * 256):
            with self.subTest(data=data[:16], length=len(data)):
                self.assertRaises(ValueError, pyskani.Sketch.from_bytes, data)

    def test_from_bytes_truncated(self):
        data = self.small.to_bytes()
        for end in (1, 4, 8, 16, 32, len(data) // 2, len(data) - 1):
            with self.subTest(end=end, length=len(data)):
                self.assertRaises(ValueError, pyskani.Sketch.from_bytes, data[:end])

    def test_from_bytes_trailing(self):
        data = self.small.to_bytes()
        for extra in (b"\x00", b"trailing", data):
            with self.subTest(extra=extra[:16]):
                self.assertRaises(ValueError, pyskani.Sketch.from_bytes, data + extra)
