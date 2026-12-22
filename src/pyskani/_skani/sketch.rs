use std::borrow::Cow;
use std::path::Component;
use std::path::Path;

use bincode::Options;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use pyo3::types::PyTuple;
use pyo3::types::PyType;
use serde::{Deserialize, Serialize};
use skani::params::SketchParams;
use skani::types::SeedBits;
use skani::types::SeedIndex;
use skani::types::SeedPosition;
use skani::types::TaggedIndex;
use smallvec::SmallVec;

use super::utils;

/// The magic number at the start of a serialized sketch.
const MAGIC: [u8; 8] = *b"PYSKANI\xFF";

/// The version of the serialization format. Must be incremented on any change
/// to `SketchData`, or to the way `skani` computes seeds and markers.
const VERSION: u32 = 1;

/// The header length: magic number, version (`u32`), payload length (`u64`).
const HEADER_LEN: usize = MAGIC.len() + 4 + 8;

/// The largest k-mer size supported by `skani` for nucleotide sequences.
const MAX_K: usize = 16;

/// A sketched genome.
///
/// A sketch can be created once with `Sketch.from_sequences`, and then be
/// added to, or used to query, any `~pyskani.Database` which has the same
/// compression, marker compression and k-mer size.
///
#[pyclass(module = "pyskani._skani")]
#[derive(Clone)]
pub struct Sketch {
    sketch: skani::types::Sketch,
}

impl AsRef<skani::types::Sketch> for Sketch {
    fn as_ref(&self) -> &skani::types::Sketch {
        &self.sketch
    }
}

impl AsMut<skani::types::Sketch> for Sketch {
    fn as_mut(&mut self) -> &mut skani::types::Sketch {
        &mut self.sketch
    }
}

impl Sketch {
    /// Sketch a single genome (adapted from `fastx_to_sketches`).
    pub(crate) fn create<'c, C>(params: &SketchParams, name: String, contigs: C, seed: bool) -> Self
    where
        C: IntoIterator<Item = &'c [u8]>,
    {
        let mut contig_count = 0;
        let mut sketch = skani::types::Sketch::new(
            params.marker_c,
            params.c,
            params.k,
            name.clone(), // file name
            params.use_aa,
        );
        // NOTE: `skani::types::Sketch::new` records `c` instead of `marker_c`.
        //       `skani` never reads the field, but it is needed here to check
        //       that a standalone sketch is compatible with a database.
        sketch.marker_c = params.marker_c;

        for (i, contig) in contigs.into_iter().enumerate() {
            if contig.len() >= skani::params::MIN_LENGTH_CONTIG {
                sketch.contigs.push(format!("{}_{}", &name, i));
                sketch
                    .contig_lengths
                    .push(contig.len() as skani::types::GnPosition);
                sketch.total_sequence_length += contig.len();
                if params.use_aa {
                    unimplemented!()
                } else {
                    skani::seeding::fmh_seeds(contig, params, contig_count, &mut sketch, seed);
                }
                contig_count += 1;
            }
        }

        // NOTE(@althonos): Repetitive k-mers computation was removed in
        //                  skani v0.3.0.

        // NOTE(@althonos): In skani v0.4.0 the seeds must be finalized once the
        //                  genome (or individual contigs) have been sketched
        sketch.finalize_seed_index();

        Self::from(sketch)
    }

    /// Check that the sketch name can be used as a file name in a database.
    pub(crate) fn check_name(&self) -> PyResult<()> {
        let name = self.sketch.file_name.as_str();
        let mut components = Path::new(name).components();
        let is_file_name = matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(component)), None) if component == name
        );
        // reject backslashes on all platforms to keep databases portable
        if is_file_name && !name.contains(['\\', '\0']) {
            Ok(())
        } else {
            Err(PyValueError::new_err(format!(
                "sketch name is not a valid file name: {:?}",
                name
            )))
        }
    }

    /// Check that the sketch can be compared to sketches with these parameters.
    pub(crate) fn check_compatible(&self, params: &SketchParams) -> PyResult<()> {
        for (parameter, actual, expected) in [
            ("compression", self.sketch.c, params.c),
            ("marker_compression", self.sketch.marker_c, params.marker_c),
            ("k", self.sketch.k, params.k),
        ] {
            if actual != expected {
                return Err(PyValueError::new_err(format!(
                    "sketch and database have different {}: {} != {}",
                    parameter, actual, expected
                )));
            }
        }
        if self.sketch.amino_acid != params.use_aa {
            return Err(PyValueError::new_err(
                "sketch and database have different sequence types",
            ));
        }
        if self.sketch.seed_index.is_none() {
            return Err(self.missing_seeds_error());
        }
        Ok(())
    }

    /// Check that the sketch can be given to `skani::chain::chain_seeds`.
    ///
    /// `skani` panics when mapping a sketch without a seed index, unless the
    /// sketch has no contigs, in which case it never accesses the index.
    pub(crate) fn check_mappable(&self) -> PyResult<()> {
        if self.sketch.seed_index.is_none() && !self.sketch.contigs.is_empty() {
            return Err(self.missing_seeds_error());
        }
        Ok(())
    }

    fn missing_seeds_error(&self) -> PyErr {
        PyValueError::new_err(format!(
            "sketch has no seeds: {:?} (sketched with `seed=False`, or without any contig of at least {} bp)",
            self.sketch.file_name,
            skani::params::MIN_LENGTH_CONTIG,
        ))
    }

    /// Serialize the sketch to a standalone buffer.
    fn encode(&self) -> bincode::Result<Vec<u8>> {
        let data = SketchData::from(&self.sketch);
        let length = payload_options().serialized_size(&data)?;
        let mut buffer = Vec::with_capacity(HEADER_LEN + length as usize);
        buffer.extend_from_slice(&MAGIC);
        buffer.extend_from_slice(&VERSION.to_le_bytes());
        buffer.extend_from_slice(&length.to_le_bytes());
        payload_options().serialize_into(&mut buffer, &data)?;
        Ok(buffer)
    }

    /// Deserialize a sketch from a standalone buffer.
    fn decode(buffer: &[u8]) -> Result<Self, String> {
        if !buffer.starts_with(&MAGIC) {
            return Err(String::from("invalid magic number"));
        }
        if buffer.len() < HEADER_LEN {
            return Err(String::from("truncated header"));
        }
        let (header, payload) = buffer.split_at(HEADER_LEN);
        let (version, length) = header[MAGIC.len()..].split_at(4);
        let version = u32::from_le_bytes(version.try_into().unwrap());
        if version != VERSION {
            return Err(format!("unsupported format version: {}", version));
        }
        let length = u64::from_le_bytes(length.try_into().unwrap());
        if payload.len() as u64 != length {
            return Err(format!(
                "expected {} bytes of data, found {}",
                length,
                payload.len()
            ));
        }
        payload_options()
            .deserialize::<SketchData>(payload)
            .map_err(|err| err.to_string())?
            .into_sketch()
            .map(Self::from)
    }
}

#[pymethods]
impl Sketch {
    /// Sketch a genome from its sequences.
    ///
    /// Arguments:
    ///     name (`str`): The name of the genome.
    ///     contigs (`str`, `bytes`, `bytearray` or `memoryview`): The contigs
    ///         of the genome.
    ///
    /// Keyword Arguments:
    ///     compression (`int`): The compression factor for sketches.
    ///     marker_compression (`int`): The compression factor for marker
    ///         k-mers. Cannot be smaller than ``compression``.
    ///     k (`int`): The size of the k-mers to use as seeds, at most 16.
    ///     seed (`bool`): Compute seed positions while sketching. Sketches
    ///         without seeds cannot be used with a `~pyskani.Database`; this
    ///         includes genomes where all contigs are shorter than 500 bp,
    ///         since these are ignored.
    ///
    /// Returns:
    ///     `~pyskani.Sketch`: The sketch of the genome.
    ///
    /// Raises:
    ///     `ValueError`: When the sketching parameters are invalid.
    ///
    #[classmethod]
    #[pyo3(signature = (name, *contigs, compression=125, marker_compression=1000, k=15, seed=true))]
    fn from_sequences<'py>(
        _cls: &Bound<'py, PyType>,
        name: String,
        contigs: &Bound<'py, PyTuple>,
        compression: usize,
        marker_compression: usize,
        k: usize,
        seed: bool,
    ) -> PyResult<Self> {
        check_params(compression, marker_compression, k).map_err(PyValueError::new_err)?;
        let params = SketchParams::new(marker_compression, compression, k, false, false);

        // Get a view on the contigs
        let contents = contigs
            .iter()
            .map(|item| utils::Text::new(item.as_borrowed()))
            .collect::<PyResult<Vec<_>>>()?;
        let views = contents.iter().map(|text| text.as_bytes());

        // Release the GIL while sketching
        let py = contigs.py();
        Ok(py.allow_threads(|| Self::create(&params, name, views, seed)))
    }

    /// Load a sketch from bytes obtained with `Sketch.to_bytes`.
    ///
    /// Arguments:
    ///     data (`bytes`): The serialized sketch.
    ///
    /// Returns:
    ///     `~pyskani.Sketch`: The deserialized sketch.
    ///
    /// Raises:
    ///     `ValueError`: When the data is malformed, truncated, followed by
    ///         trailing bytes, or uses an unsupported format version.
    ///
    /// Caution:
    ///     Only load data from a trusted cache. The structure of the data is
    ///     validated, but there is no checksum or signature, so altered seeds
    ///     or markers may silently give wrong results.
    ///
    #[classmethod]
    fn from_bytes<'py>(_cls: &Bound<'py, PyType>, data: &Bound<'py, PyBytes>) -> PyResult<Self> {
        let buffer = data.as_bytes();
        data.py()
            .allow_threads(|| Self::decode(buffer))
            .map_err(|err| PyValueError::new_err(format!("invalid sketch data: {}", err)))
    }

    /// Serialize the sketch to a compact, standalone binary format.
    ///
    /// The format is versioned, and only intended for caching sketches: it is
    /// not compatible with the files written by ``skani``, and may change
    /// between ``pyskani`` releases.
    ///
    /// Returns:
    ///     `bytes`: The serialized sketch, for use with `Sketch.from_bytes`.
    ///
    fn to_bytes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        py.allow_threads(|| self.encode())
            .map(|buffer| PyBytes::new(py, &buffer))
            .map_err(|err| PyValueError::new_err(err.to_string()))
    }

    #[getter]
    fn get_name(&self) -> &str {
        &self.sketch.file_name
    }

    #[getter]
    fn get_c(&self) -> usize {
        self.sketch.c
    }

    #[getter]
    fn get_amino_acid(&self) -> bool {
        self.sketch.amino_acid
    }
}

impl From<skani::types::Sketch> for Sketch {
    fn from(sketch: skani::types::Sketch) -> Self {
        Self { sketch }
    }
}

impl From<skani::types::LegacySketch> for Sketch {
    fn from(sketch: skani::types::LegacySketch) -> Self {
        Self { sketch: sketch.0 }
    }
}

impl From<LegacySketch> for Sketch {
    fn from(value: LegacySketch) -> Self {
        skani::types::Sketch {
            file_name: value.file_name,
            seed_index: None,
            contigs: value.contigs,
            total_sequence_length: value.total_sequence_length,
            contig_lengths: value.contig_lengths,
            repetitive_kmers: value.repetitive_kmers,
            marker_seeds: value.marker_seeds,
            marker_c: value.marker_c,
            c: value.c,
            k: value.k,
            contig_order: value.contig_order,
            individual_contig: value.individual_contig,
            amino_acid: value.amino_acid,
        }
        .into()
    }
}

/// Check that sketching parameters are supported by `skani`.
fn check_params(c: usize, marker_c: usize, k: usize) -> Result<(), String> {
    // `skani` converts the compression to `i32` when mapping
    if c == 0 || c > i32::MAX as usize {
        Err(format!(
            "compression must be between 1 and {}, got {}",
            i32::MAX,
            c
        ))
    } else if marker_c < c {
        Err(format!(
            "marker_compression ({}) cannot be smaller than compression ({})",
            marker_c, c
        ))
    } else if k == 0 || k > MAX_K {
        Err(format!("k must be between 1 and {}, got {}", MAX_K, k))
    } else {
        Ok(())
    }
}

/// The `bincode` options for the payload of a serialized sketch.
fn payload_options() -> impl Options {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .reject_trailing_bytes()
}

/// The payload of a serialized (nucleotide) sketch.
///
/// This is independent from the `Serialize` implementation of `skani`, so that
/// the layout is only tied to `VERSION`, and so that the seed index can be
/// validated before being rebuilt.
#[derive(Serialize, Deserialize)]
struct SketchData<'a> {
    c: usize,
    marker_c: usize,
    k: usize,
    name: Cow<'a, str>,
    contigs: Cow<'a, [String]>,
    contig_lengths: Cow<'a, [skani::types::GnPosition]>,
    /// The markers, sorted so that the output is deterministic.
    markers: Vec<skani::types::MarkerBits>,
    /// The seeds and their positions, sorted, or `None` without seeds.
    seeds: Option<(Cow<'a, [SeedBits]>, Cow<'a, [SeedPosition]>)>,
}

impl<'a> From<&'a skani::types::Sketch> for SketchData<'a> {
    fn from(sketch: &'a skani::types::Sketch) -> Self {
        let mut markers = sketch.marker_seeds.iter().copied().collect::<Vec<_>>();
        markers.sort_unstable();
        Self {
            c: sketch.c,
            marker_c: sketch.marker_c,
            k: sketch.k,
            name: Cow::Borrowed(&sketch.file_name),
            contigs: Cow::Borrowed(&sketch.contigs),
            contig_lengths: Cow::Borrowed(&sketch.contig_lengths),
            markers,
            seeds: sketch
                .seed_index
                .as_ref()
                .map(|index| (index.seeds().into(), index.positions().into())),
        }
    }
}

impl SketchData<'_> {
    /// Rebuild the sketch, checking the invariants `skani` relies on.
    fn into_sketch(self) -> Result<skani::types::Sketch, String> {
        check_params(self.c, self.marker_c, self.k)?;
        if self.contigs.len() != self.contig_lengths.len() {
            return Err(String::from("inconsistent number of contigs"));
        }
        let seed_index = match self.seeds {
            None => None,
            Some((seeds, positions)) => {
                if seeds.len() != positions.len() {
                    return Err(String::from("inconsistent number of seeds"));
                }
                let is_sorted = (1..seeds.len())
                    .all(|i| (seeds[i - 1], positions[i - 1]) <= (seeds[i], positions[i]));
                if !is_sorted {
                    return Err(String::from("seeds are not sorted"));
                }
                let in_bounds = positions.iter().all(|position| {
                    self.contig_lengths
                        .get(position.contig_index() as usize)
                        .is_some_and(|&length| position.pos < length)
                });
                if !in_bounds {
                    return Err(String::from("seed position out of bounds"));
                }
                let distinct = seeds.chunk_by(|a, b| a == b).count() as u32;
                Some(SeedIndex::from_parts(
                    seeds.into_owned(),
                    positions.into_owned(),
                    distinct,
                ))
            }
        };
        Ok(skani::types::Sketch {
            file_name: self.name.into_owned(),
            seed_index,
            total_sequence_length: self.contig_lengths.iter().map(|&x| x as usize).sum(),
            contigs: self.contigs.into_owned(),
            contig_lengths: self.contig_lengths.into_owned(),
            marker_seeds: self.markers.into_iter().collect(),
            marker_c: self.marker_c,
            c: self.c,
            k: self.k,
            ..Default::default()
        })
    }
}

/// A sketch as defined in `skani <=0.3`.
#[derive(Serialize, Deserialize)]
pub(crate) struct LegacySketch {
    file_name: String,
    kmer_seeds_k: Option<skani::types::KmerSeeds>,
    multi_position_storage: skani::types::MultiPositionStorage,
    contigs: Vec<String>,
    total_sequence_length: usize,
    contig_lengths: Vec<skani::types::GnPosition>,
    repetitive_kmers: usize,
    marker_seeds: skani::types::MMHashSet<skani::types::MarkerBits>,
    marker_c: usize,
    c: usize,
    k: usize,
    contig_order: usize,
    individual_contig: bool,
    amino_acid: bool,
}

impl From<Sketch> for LegacySketch {
    fn from(value: Sketch) -> Self {
        // Ensure the seed index is finalized, otherwise we won't be able
        // to access the arrays
        let mut index = value.sketch.seed_index.clone().unwrap_or_default();
        index.finalize();
        // Rebuild the original kmer_seeds_k
        let mut multi_position_storage = Vec::new();
        let mut kmer_seeds_k = skani::types::KmerSeeds::default(); // <SeedBits, u64> where u64 is a TaggedIndex
        for run in index.runs() {
            if run.positions.len() == 1 {
                kmer_seeds_k.insert(
                    run.seed,
                    skani::types::TaggedIndex::single(&run.positions[0]),
                );
            } else {
                let storage_index = multi_position_storage.len();
                let storage_vec = multi_position_storage.push_mut(SmallVec::default());
                kmer_seeds_k.insert(run.seed, TaggedIndex::multiple(storage_index));
                for &seed_position in run.positions {
                    storage_vec.push(seed_position);
                }
            }
        }
        // Return the legacy sketch
        LegacySketch {
            file_name: value.sketch.file_name,
            kmer_seeds_k: Some(kmer_seeds_k),
            multi_position_storage: multi_position_storage,
            contigs: value.sketch.contigs,
            total_sequence_length: value.sketch.total_sequence_length,
            contig_lengths: value.sketch.contig_lengths,
            repetitive_kmers: value.sketch.repetitive_kmers,
            marker_seeds: value.sketch.marker_seeds,
            marker_c: value.sketch.marker_c,
            c: value.sketch.c,
            k: value.sketch.k,
            contig_order: value.sketch.contig_order,
            individual_contig: value.sketch.individual_contig,
            amino_acid: value.sketch.amino_acid,
        }
    }
}
