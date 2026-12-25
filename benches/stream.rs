// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
use std::env;
use std::fs;
use std::fs::File;
use std::future::Future;
use std::hint::black_box;
use std::io::BufRead;
use std::io::BufReader;
use std::io::BufWriter;
use std::io::Cursor;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;
use std::time::Duration;

use criterion::BenchmarkId;
use criterion::Criterion;
use criterion::Throughput;
use criterion::criterion_group;
use criterion::criterion_main;
use qubit_codec::ByteOrder;
use qubit_codec::LittleEndian;
use qubit_codec_binary::NonStrict;
use qubit_io::AsyncBufferedInput;
use qubit_io::AsyncBufferedOutput;
use qubit_io::AsyncInput;
use qubit_io::AsyncOutput;
use qubit_io::BufferedOutputRecovery;
use qubit_io::ByteInput;
use qubit_io::Input;
use qubit_io::Output;
use qubit_io_binary::AsyncBinaryReadExt;
use qubit_io_binary::AsyncBinaryWriteExt;
use qubit_io_binary::BinaryReadExt;
use qubit_io_binary::BinaryReader;
use qubit_io_binary::BinaryWriteExt;
use qubit_io_binary::BinaryWriter;
use qubit_io_binary::BufferedBinaryReader;
use qubit_io_binary::BufferedBinaryWriter;
use qubit_io_binary::BufferedLeb128Reader;
use qubit_io_binary::BufferedLeb128Writer;
use qubit_io_binary::BufferedZigZagReader;
use qubit_io_binary::BufferedZigZagWriter;
use qubit_io_binary::Leb128ReadExt;
use qubit_io_binary::Leb128Reader;
use qubit_io_binary::Leb128WriteExt;
use qubit_io_binary::Leb128Writer;
use qubit_io_binary::StringReadExt;
use qubit_io_binary::StringWriteExt;
use qubit_io_binary::ZigZagReadExt;
use qubit_io_binary::ZigZagReader;
use qubit_io_binary::ZigZagWriteExt;
use qubit_io_binary::ZigZagWriter;

const BINARY_BATCH: usize = 1_048_576;
const BINARY_REPEAT: usize = 32;
const BINARY_RECORD_BYTES: usize = 41;
const MICRO_VALUE_COUNT: usize = 32_768;
const VARINT_COUNT: usize = 262_144;
const VARINT_REPEAT: usize = 64;
const MIXED_FIELD_COUNT: usize = 131_072;
const ASYNC_VALUE_COUNT: usize = 8_192;
const STREAM_BENCH_GROUP_ENV: &str = "QUBIT_IO_STREAM_BENCH_GROUP";
const STREAM_BENCH_GROUP_NAMES: [&str; 7] = [
    "micro_binary_pipeline",
    "memory_mixed_binary_pipeline",
    "prod_binary_pipeline",
    "prod_mixed_binary_pipeline",
    "prod_varints",
    "prod_signed_varints",
    "async_binary_pipeline",
];

#[derive(Clone, Copy)]
enum StreamBenchGroup {
    MicroBinaryPipeline,
    MemoryMixedBinaryPipeline,
    BinaryPipeline,
    MixedBinaryPipeline,
    Varints,
    SignedVarints,
    AsyncBinaryPipeline,
}

fn selected_stream_bench_group() -> Option<StreamBenchGroup> {
    let value = match env::var(STREAM_BENCH_GROUP_ENV) {
        Ok(value) => value,
        Err(env::VarError::NotPresent) => return None,
        Err(error) => panic!("{STREAM_BENCH_GROUP_ENV} is invalid: {error}"),
    };

    Some(match value.as_str() {
        "micro_binary_pipeline" => StreamBenchGroup::MicroBinaryPipeline,
        "memory_mixed_binary_pipeline" => StreamBenchGroup::MemoryMixedBinaryPipeline,
        "prod_binary_pipeline" => StreamBenchGroup::BinaryPipeline,
        "prod_mixed_binary_pipeline" => StreamBenchGroup::MixedBinaryPipeline,
        "prod_varints" => StreamBenchGroup::Varints,
        "prod_signed_varints" => StreamBenchGroup::SignedVarints,
        "async_binary_pipeline" => StreamBenchGroup::AsyncBinaryPipeline,
        _ => panic!(
            "{STREAM_BENCH_GROUP_ENV}={value:?} is unsupported; expected one of: {}",
            STREAM_BENCH_GROUP_NAMES.join(", ")
        ),
    })
}

struct BenchmarkFiles {
    dir: tempfile::TempDir,
}

impl BenchmarkFiles {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("qubit-io-binary-stream-bench-")
            .tempdir()
            .expect("benchmark temp directory should be created");
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}

struct ChunkedMemoryInput<'a> {
    bytes: &'a [u8],
    position: usize,
    chunk_size: usize,
}

impl<'a> ChunkedMemoryInput<'a> {
    fn new(bytes: &'a [u8], chunk_size: usize) -> Self {
        Self {
            bytes,
            position: 0,
            chunk_size,
        }
    }
}

impl Read for ChunkedMemoryInput<'_> {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        let remaining = &self.bytes[self.position..];
        let count = remaining.len().min(output.len()).min(self.chunk_size);
        output[..count].copy_from_slice(&remaining[..count]);
        self.position += count;
        Ok(count)
    }
}

struct ChunkedMemoryOutput {
    bytes: Vec<u8>,
    chunk_size: usize,
}

impl ChunkedMemoryOutput {
    fn new(chunk_size: usize) -> Self {
        Self {
            bytes: Vec::new(),
            chunk_size,
        }
    }

    fn into_inner(self) -> Vec<u8> {
        self.bytes
    }
}

impl Write for ChunkedMemoryOutput {
    fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
        let count = input.len().min(self.chunk_size);
        self.bytes.extend_from_slice(&input[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct ReadyAsyncInput {
    bytes: Vec<u8>,
    position: usize,
    chunk_size: usize,
}

impl ReadyAsyncInput {
    fn new(bytes: &[u8], chunk_size: usize) -> Self {
        Self {
            bytes: bytes.to_vec(),
            position: 0,
            chunk_size,
        }
    }
}

impl AsyncInput for ReadyAsyncInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        output: &mut [u8],
        index: usize,
        count: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        // SAFETY: The benchmark input has no self-referential fields and is
        // never moved while pinned.
        let this = unsafe { self.get_unchecked_mut() };
        let remaining = this.bytes.len().saturating_sub(this.position);
        let read = remaining.min(count).min(this.chunk_size);
        if read == 0 {
            return Poll::Ready(Ok(0));
        }
        output[index..index + read].copy_from_slice(&this.bytes[this.position..this.position + read]);
        this.position += read;
        Poll::Ready(Ok(read))
    }
}

struct ReadyAsyncOutput {
    bytes: Vec<u8>,
    chunk_size: usize,
}

impl ReadyAsyncOutput {
    const fn new(chunk_size: usize) -> Self {
        Self {
            bytes: Vec::new(),
            chunk_size,
        }
    }

    fn into_inner(self) -> Vec<u8> {
        self.bytes
    }
}

impl AsyncOutput for ReadyAsyncOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        // SAFETY: The benchmark output has no self-referential fields and is
        // never moved while pinned.
        let this = unsafe { self.get_unchecked_mut() };
        let written = count.min(this.chunk_size);
        this.bytes.extend_from_slice(&input[index..index + written]);
        Poll::Ready(Ok(written))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

fn run_ready_async<F>(future: F) -> F::Output
where
    F: Future,
{
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
}

#[derive(Clone, Copy)]
struct Record {
    id: u64,
    user_id: u32,
    flag: u8,
    delta: i64,
    score: f32,
    weight: f64,
    ts_ms: u64,
}

#[derive(Clone, Copy)]
struct PseudoRng {
    state: u64,
    has_normal_cache: bool,
    normal_cache: f64,
}

impl PseudoRng {
    const fn new(seed: u64) -> Self {
        Self {
            state: seed,
            has_normal_cache: false,
            normal_cache: 0.0,
        }
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        let mut z = self.state;
        self.state = self.state.wrapping_add(0x9E3779B97F4A7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }

    #[inline]
    fn next_unit_f64(&mut self) -> f64 {
        ((self.next_u64() as f64) + 1.0) / ((u64::MAX as f64) + 2.0)
    }

    #[inline]
    fn next_normal_f64(&mut self) -> f64 {
        if self.has_normal_cache {
            self.has_normal_cache = false;
            return self.normal_cache;
        }

        loop {
            let u1 = self.next_unit_f64();
            let u2 = self.next_unit_f64();
            if u1 > 0.0 {
                let magnitude = (-2.0 * u1.ln()).sqrt();
                let angle = std::f64::consts::PI * 2.0 * u2;
                self.has_normal_cache = true;
                self.normal_cache = magnitude * angle.sin();
                return magnitude * angle.cos();
            }
        }
    }

    #[inline]
    fn next_normal_u64(&mut self, mean: f64, stddev: f64) -> u64 {
        let mut sample = self.next_normal_f64() * stddev + mean;
        if sample.is_nan() {
            sample = mean;
        }
        if sample <= 0.0 {
            0
        } else if sample >= (u64::MAX as f64) {
            u64::MAX
        } else {
            sample.round() as u64
        }
    }

    #[inline]
    fn next_normal_i64(&mut self, mean: f64, stddev: f64) -> i64 {
        let mut sample = self.next_normal_f64() * stddev + mean;
        if sample.is_nan() {
            sample = mean;
        }
        sample = sample.clamp(i64::MIN as f64, i64::MAX as f64);
        sample.round() as i64
    }

    #[inline]
    fn gen_record(&mut self, idx: u64) -> Record {
        let id_noise = self.next_normal_u64(2_000_000.0, 150_000.0);
        let user_noise = self.next_normal_u64(200_000.0, 40_000.0);
        let delta = self.next_normal_i64(0.0, 5_000_000.0);
        let score_noise = self.next_normal_f64() * 0.25;
        let weight_noise = self.next_normal_f64() * 50.0;

        Record {
            id: idx.wrapping_mul(1_000_003) ^ id_noise,
            user_id: (user_noise as u32).wrapping_add(1_024),
            flag: (idx.wrapping_add(self.next_u64()) % 8) as u8,
            delta,
            score: (0.5 + score_noise).clamp(0.0, 1.0) as f32,
            weight: (500.0 + weight_noise).max(0.0),
            ts_ms: (idx << 8).wrapping_add(id_noise),
        }
    }
}

#[inline]
fn build_records() -> Vec<Record> {
    let mut rng = PseudoRng::new(0x1234_5678_9abc_def0);
    (0..BINARY_BATCH as u64).map(|idx| rng.gen_record(idx)).collect()
}

fn build_micro_values() -> Vec<u64> {
    let mut random = PseudoRng::new(0xFEDC_BA98_7654_3210);
    (0..MICRO_VALUE_COUNT).map(|_| random.next_u64()).collect()
}

fn write_micro_values_ext(values: &[u64]) -> Vec<u8> {
    let mut output = ChunkedMemoryOutput::new(7);
    for &value in values {
        output.write_u64_le(value).expect("extension write should succeed");
    }
    output.into_inner()
}

fn write_micro_values_wrapper(values: &[u64]) -> Vec<u8> {
    let mut writer = BinaryWriter::<_, LittleEndian>::new(ChunkedMemoryOutput::new(7));
    for &value in values {
        writer.write_u64(value).expect("wrapper write should succeed");
    }
    writer.into_inner().into_inner()
}

fn write_micro_values_buffered(values: &[u64]) -> Vec<u8> {
    let mut writer = BufferedBinaryWriter::<_, LittleEndian>::with_capacity(ChunkedMemoryOutput::new(7), 16);
    for &value in values {
        writer.write_u64(value).expect("buffered write should succeed");
    }
    Output::flush(&mut writer).expect("buffered writer should flush");
    let (output, pending) = writer.into_parts();
    assert!(
        matches!(pending, BufferedOutputRecovery::Pending(buffer) if buffer.readable().is_empty()),
        "flushed writer retained bytes or entered an indeterminate state"
    );
    output.into_inner()
}

fn read_micro_values_ext(bytes: &[u8]) -> u64 {
    let mut input = ChunkedMemoryInput::new(bytes, 7);
    values_digest((0..MICRO_VALUE_COUNT).map(|_| input.read_u64_le().expect("extension read should succeed")))
}

fn read_micro_values_wrapper(bytes: &[u8]) -> u64 {
    let mut reader = BinaryReader::<_, LittleEndian>::new(ChunkedMemoryInput::new(bytes, 7));
    values_digest((0..MICRO_VALUE_COUNT).map(|_| reader.read_u64().expect("wrapper read should succeed")))
}

fn read_micro_values_buffered(bytes: &[u8]) -> u64 {
    let mut reader = BufferedBinaryReader::<_, LittleEndian>::with_capacity(ChunkedMemoryInput::new(bytes, 7), 16);
    values_digest((0..MICRO_VALUE_COUNT).map(|_| reader.read_u64().expect("buffered read should succeed")))
}

fn values_digest(values: impl Iterator<Item = u64>) -> u64 {
    values.fold(0, |digest, value| digest ^ value)
}

#[inline]
fn write_records_wrapper_file(records: &[Record], path: &Path) {
    let file = File::create(path).expect("binary wrapper output file should be created");
    let buffer = BufWriter::new(file);
    let mut writer = BinaryWriter::<_, LittleEndian>::new(buffer);

    for value in records {
        writer.write_u64(value.id).unwrap();
        writer.write_u32(value.user_id).unwrap();
        writer.write_u8(value.flag).unwrap();
        writer.write_i64(value.delta).unwrap();
        writer.write_f32(value.score).unwrap();
        writer.write_f64(value.weight).unwrap();
        writer.write_u64(value.ts_ms).unwrap();
    }

    let mut inner = writer.into_inner();
    Write::flush(&mut inner).expect("binary wrapper output file should flush");
}

#[inline]
fn write_records_ext_file(records: &[Record], path: &Path) {
    let file = File::create(path).expect("binary ext output file should be created");
    let mut writer = BufWriter::new(file);

    for value in records {
        writer.write_u64_le(value.id).unwrap();
        writer.write_u32_le(value.user_id).unwrap();
        writer.write_u8(value.flag).unwrap();
        writer.write_i64_le(value.delta).unwrap();
        writer.write_f32_le(value.score).unwrap();
        writer.write_f64_le(value.weight).unwrap();
        writer.write_u64_le(value.ts_ms).unwrap();
    }

    Write::flush(&mut writer).expect("binary ext output file should flush");
}

#[inline]
fn write_records_std_native_file(records: &[Record], path: &Path) {
    let file = File::create(path).expect("binary std native output file should be created");
    let mut writer = BufWriter::new(file);

    for value in records {
        writer.write_all(&value.id.to_le_bytes()).unwrap();
        writer.write_all(&value.user_id.to_le_bytes()).unwrap();
        writer.write_all(&[value.flag]).unwrap();
        writer.write_all(&value.delta.to_le_bytes()).unwrap();
        writer.write_all(&value.score.to_le_bytes()).unwrap();
        writer.write_all(&value.weight.to_le_bytes()).unwrap();
        writer.write_all(&value.ts_ms.to_le_bytes()).unwrap();
    }

    Write::flush(&mut writer).expect("binary std native output file should flush");
}

#[inline]
fn write_records_buffered_file(records: &[Record], path: &Path) {
    let file = File::create(path).expect("binary buffered output file should be created");
    let mut writer = BufferedBinaryWriter::<_, LittleEndian>::new(file);

    for value in records {
        writer.write_u64(value.id).unwrap();
        writer.write_u32(value.user_id).unwrap();
        writer.write_u8(value.flag).unwrap();
        writer.write_i64(value.delta).unwrap();
        writer.write_f32(value.score).unwrap();
        writer.write_f64(value.weight).unwrap();
        writer.write_u64(value.ts_ms).unwrap();
    }

    Output::flush(&mut writer).expect("binary buffered output file should flush");
}

#[inline]
fn read_records_wrapper_file<const VALIDATE: bool>(path: &Path, expected: &[Record]) {
    let file = File::open(path).expect("binary wrapper input file should open");
    let buffer = BufReader::new(file);
    let mut reader = BinaryReader::<_, LittleEndian>::new(buffer);
    let mut digest = 0u64;
    if VALIDATE {
        assert_eq!(expected.len(), BINARY_BATCH);
    }

    for index in 0..BINARY_BATCH {
        let id = reader.read_u64().unwrap();
        let user_id = reader.read_u32().unwrap();
        let flag = reader.read_u8().unwrap();
        let delta = reader.read_i64().unwrap();
        let score = reader.read_f32().unwrap();
        let weight = reader.read_f64().unwrap();
        let ts_ms = reader.read_u64().unwrap();

        if VALIDATE {
            let value = expected.get(index).expect("validated record count");
            assert_eq!(id, value.id, "{} record {index}: id", path.display());
            assert_eq!(user_id, value.user_id, "{} record {index}: user_id", path.display());
            assert_eq!(flag, value.flag, "{} record {index}: flag", path.display());
            assert_eq!(delta, value.delta, "{} record {index}: delta", path.display());
            assert_eq!(
                score.to_bits(),
                value.score.to_bits(),
                "{} record {index}: score",
                path.display()
            );
            assert_eq!(
                weight.to_bits(),
                value.weight.to_bits(),
                "{} record {index}: weight",
                path.display()
            );
            assert_eq!(ts_ms, value.ts_ms, "{} record {index}: ts_ms", path.display());
        }

        digest ^= id;
        digest ^= user_id as u64;
        digest ^= u64::from(flag);
        digest ^= delta as u64;
        digest ^= score.to_bits() as u64;
        digest ^= weight.to_bits();
        digest ^= ts_ms;
    }

    black_box(digest);
}

#[inline]
fn read_records_ext_file<const VALIDATE: bool>(path: &Path, expected: &[Record]) {
    let file = File::open(path).expect("binary ext input file should open");
    let mut reader = BufReader::new(file);
    let mut digest = 0u64;
    if VALIDATE {
        assert_eq!(expected.len(), BINARY_BATCH);
    }

    for index in 0..BINARY_BATCH {
        let id = reader.read_u64_le().unwrap();
        let user_id = reader.read_u32_le().unwrap();
        let flag = reader.read_u8().unwrap();
        let delta = reader.read_i64_le().unwrap();
        let score = reader.read_f32_le().unwrap();
        let weight = reader.read_f64_le().unwrap();
        let ts_ms = reader.read_u64_le().unwrap();

        if VALIDATE {
            let value = expected.get(index).expect("validated record count");
            assert_eq!(id, value.id, "{} record {index}: id", path.display());
            assert_eq!(user_id, value.user_id, "{} record {index}: user_id", path.display());
            assert_eq!(flag, value.flag, "{} record {index}: flag", path.display());
            assert_eq!(delta, value.delta, "{} record {index}: delta", path.display());
            assert_eq!(
                score.to_bits(),
                value.score.to_bits(),
                "{} record {index}: score",
                path.display()
            );
            assert_eq!(
                weight.to_bits(),
                value.weight.to_bits(),
                "{} record {index}: weight",
                path.display()
            );
            assert_eq!(ts_ms, value.ts_ms, "{} record {index}: ts_ms", path.display());
        }

        digest ^= id;
        digest ^= user_id as u64;
        digest ^= u64::from(flag);
        digest ^= delta as u64;
        digest ^= score.to_bits() as u64;
        digest ^= weight.to_bits();
        digest ^= ts_ms;
    }

    black_box(digest);
}

#[inline]
fn read_records_std_native_file<const VALIDATE: bool>(path: &Path, expected: &[Record]) {
    let file = File::open(path).expect("binary std native input file should open");
    let mut reader = BufReader::new(file);
    let mut digest = 0u64;
    if VALIDATE {
        assert_eq!(expected.len(), BINARY_BATCH);
    }
    let mut u64_buffer = [0u8; 8];
    let mut u32_buffer = [0u8; 4];
    let mut u8_buffer = [0u8; 1];

    for index in 0..BINARY_BATCH {
        reader.read_exact(&mut u64_buffer).unwrap();
        let id = u64::from_le_bytes(u64_buffer);
        reader.read_exact(&mut u32_buffer).unwrap();
        let user_id = u32::from_le_bytes(u32_buffer);
        reader.read_exact(&mut u8_buffer).unwrap();
        let flag = u8_buffer[0];
        reader.read_exact(&mut u64_buffer).unwrap();
        let delta = i64::from_le_bytes(u64_buffer);
        reader.read_exact(&mut u32_buffer).unwrap();
        let score = f32::from_le_bytes(u32_buffer);
        reader.read_exact(&mut u64_buffer).unwrap();
        let weight = f64::from_le_bytes(u64_buffer);
        reader.read_exact(&mut u64_buffer).unwrap();
        let ts_ms = u64::from_le_bytes(u64_buffer);

        if VALIDATE {
            let value = expected.get(index).expect("validated record count");
            assert_eq!(id, value.id, "{} record {index}: id", path.display());
            assert_eq!(user_id, value.user_id, "{} record {index}: user_id", path.display());
            assert_eq!(flag, value.flag, "{} record {index}: flag", path.display());
            assert_eq!(delta, value.delta, "{} record {index}: delta", path.display());
            assert_eq!(
                score.to_bits(),
                value.score.to_bits(),
                "{} record {index}: score",
                path.display()
            );
            assert_eq!(
                weight.to_bits(),
                value.weight.to_bits(),
                "{} record {index}: weight",
                path.display()
            );
            assert_eq!(ts_ms, value.ts_ms, "{} record {index}: ts_ms", path.display());
        }

        digest ^= id;
        digest ^= user_id as u64;
        digest ^= u64::from(flag);
        digest ^= delta as u64;
        digest ^= score.to_bits() as u64;
        digest ^= weight.to_bits();
        digest ^= ts_ms;
    }

    black_box(digest);
}

#[inline]
fn read_records_buffered_file<const VALIDATE: bool>(path: &Path, expected: &[Record]) {
    let file = File::open(path).expect("binary buffered input file should open");
    let mut reader = BufferedBinaryReader::<_, LittleEndian>::new(file);
    let mut digest = 0u64;
    if VALIDATE {
        assert_eq!(expected.len(), BINARY_BATCH);
    }

    for index in 0..BINARY_BATCH {
        let id = reader.read_u64().unwrap();
        let user_id = reader.read_u32().unwrap();
        let flag = reader.read_u8().unwrap();
        let delta = reader.read_i64().unwrap();
        let score = reader.read_f32().unwrap();
        let weight = reader.read_f64().unwrap();
        let ts_ms = reader.read_u64().unwrap();

        if VALIDATE {
            let value = expected.get(index).expect("validated record count");
            assert_eq!(id, value.id, "{} record {index}: id", path.display());
            assert_eq!(user_id, value.user_id, "{} record {index}: user_id", path.display());
            assert_eq!(flag, value.flag, "{} record {index}: flag", path.display());
            assert_eq!(delta, value.delta, "{} record {index}: delta", path.display());
            assert_eq!(
                score.to_bits(),
                value.score.to_bits(),
                "{} record {index}: score",
                path.display()
            );
            assert_eq!(
                weight.to_bits(),
                value.weight.to_bits(),
                "{} record {index}: weight",
                path.display()
            );
            assert_eq!(ts_ms, value.ts_ms, "{} record {index}: ts_ms", path.display());
        }

        digest ^= id;
        digest ^= user_id as u64;
        digest ^= u64::from(flag);
        digest ^= delta as u64;
        digest ^= score.to_bits() as u64;
        digest ^= weight.to_bits();
        digest ^= ts_ms;
    }

    black_box(digest);
}

#[derive(Clone, Copy)]
enum UlebField {
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    Usize(usize),
    U128(u128),
}

#[derive(Clone, Copy)]
enum ZigZagField {
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    Isize(isize),
    I128(i128),
}

fn uleb_field_value(field: &UlebField) -> u128 {
    match *field {
        UlebField::U8(value) => u128::from(value),
        UlebField::U16(value) => u128::from(value),
        UlebField::U32(value) => u128::from(value),
        UlebField::U64(value) => u128::from(value),
        UlebField::Usize(value) => value as u128,
        UlebField::U128(value) => value,
    }
}

fn zigzag_field_value(field: &ZigZagField) -> i128 {
    match *field {
        ZigZagField::I8(value) => i128::from(value),
        ZigZagField::I16(value) => i128::from(value),
        ZigZagField::I32(value) => i128::from(value),
        ZigZagField::I64(value) => i128::from(value),
        ZigZagField::Isize(value) => value as i128,
        ZigZagField::I128(value) => value,
    }
}

#[inline]
fn build_uleb_fields() -> Vec<UlebField> {
    let mut rng = PseudoRng::new(0xCAFE_BABE_1234_5678);
    let mut fields = Vec::with_capacity(VARINT_COUNT);

    for _ in 0..VARINT_COUNT {
        let field = match rng.next_u64() % 6 {
            0 => UlebField::U8(rng.next_normal_u64(128.0, 64.0).min(u64::from(u8::MAX)) as u8),
            1 => UlebField::U16(rng.next_normal_u64(8_192.0, 6_000.0).min(u64::from(u16::MAX)) as u16),
            2 => UlebField::U32(rng.next_normal_u64(1_000_000.0, 600_000.0).min(u64::from(u32::MAX)) as u32),
            3 => UlebField::U64(random_u64_value(&mut rng)),
            4 => UlebField::Usize(random_u64_value(&mut rng) as usize),
            _ => UlebField::U128(random_u128_value(&mut rng)),
        };
        fields.push(field);
    }

    fields
}

#[inline]
fn build_zigzag_fields() -> Vec<ZigZagField> {
    let mut rng = PseudoRng::new(0xDEAD_BEEF_0000_1111);
    let mut fields = Vec::with_capacity(VARINT_COUNT);

    for _ in 0..VARINT_COUNT {
        let field = match rng.next_u64() % 6 {
            0 => ZigZagField::I8(clamp_i64_to_i8(rng.next_normal_i64(0.0, 64.0))),
            1 => ZigZagField::I16(clamp_i64_to_i16(rng.next_normal_i64(0.0, 8_000.0))),
            2 => ZigZagField::I32(clamp_i64_to_i32(rng.next_normal_i64(0.0, 600_000.0))),
            3 => ZigZagField::I64(random_i64_value(&mut rng)),
            4 => ZigZagField::Isize(random_i64_value(&mut rng) as isize),
            _ => ZigZagField::I128(random_i128_value(&mut rng)),
        };
        fields.push(field);
    }

    fields
}

#[inline]
fn random_u64_value(rng: &mut PseudoRng) -> u64 {
    if rng.next_u64().is_multiple_of(1024) {
        rng.next_u64()
    } else {
        rng.next_normal_u64(25_000_000.0, 18_000_000.0)
    }
}

#[inline]
fn random_u128_value(rng: &mut PseudoRng) -> u128 {
    if rng.next_u64().is_multiple_of(1024) {
        (u128::from(rng.next_u64()) << 64) | u128::from(rng.next_u64())
    } else {
        u128::from(rng.next_normal_u64(1_000_000_000_000.0, 800_000_000_000.0))
    }
}

#[inline]
fn random_i64_value(rng: &mut PseudoRng) -> i64 {
    if rng.next_u64().is_multiple_of(1024) {
        rng.next_u64() as i64
    } else {
        rng.next_normal_i64(0.0, 18_000_000.0)
    }
}

#[inline]
fn random_i128_value(rng: &mut PseudoRng) -> i128 {
    if rng.next_u64().is_multiple_of(1024) {
        let raw = (u128::from(rng.next_u64()) << 64) | u128::from(rng.next_u64());
        raw as i128
    } else {
        i128::from(rng.next_normal_i64(0.0, 800_000_000_000.0))
    }
}

#[inline]
fn clamp_i64_to_i8(value: i64) -> i8 {
    value.clamp(i64::from(i8::MIN), i64::from(i8::MAX)) as i8
}

#[inline]
fn clamp_i64_to_i16(value: i64) -> i16 {
    value.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16
}

#[inline]
fn clamp_i64_to_i32(value: i64) -> i32 {
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

#[inline]
fn invalid_leb128_error() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid LEB128 value")
}

#[inline]
fn unexpected_leb128_eof_error() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "truncated LEB128 value")
}

#[inline]
fn write_uleb_std_manual<W>(writer: &mut W, mut value: u128) -> std::io::Result<()>
where
    W: Write,
{
    let mut buffer = [0u8; 19];
    let mut length = 0usize;

    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        buffer[length] = byte;
        length += 1;

        if value == 0 {
            return writer.write_all(&buffer[..length]);
        }
    }
}

#[inline]
fn read_uleb_std_manual<R>(reader: &mut R, max_value: u128) -> std::io::Result<u128>
where
    R: BufRead,
{
    let mut value = 0u128;
    let mut shift = 0u32;

    loop {
        let (consumed, finished, invalid) = {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                return Err(unexpected_leb128_eof_error());
            }

            let mut consumed = 0usize;
            let mut finished = false;
            let mut invalid = false;

            for &byte in available {
                consumed += 1;
                let payload = u128::from(byte & 0x7f);
                if shift >= 128 {
                    invalid = payload != 0;
                } else {
                    value |= payload << shift;
                }

                if byte & 0x80 == 0 {
                    finished = true;
                    break;
                }

                shift = shift.saturating_add(7);
                if shift > 128 {
                    invalid = true;
                    break;
                }
            }

            (consumed, finished, invalid)
        };

        reader.consume(consumed);
        if invalid || (finished && value > max_value) {
            return Err(invalid_leb128_error());
        }
        if finished {
            return Ok(value);
        }
    }
}

#[inline]
fn zigzag_encode_std_manual(value: i128, sign_shift: u32) -> u128 {
    ((value << 1) ^ (value >> sign_shift)) as u128
}

#[inline]
fn zigzag_decode_std_manual(value: u128) -> i128 {
    ((value >> 1) as i128) ^ -((value & 1) as i128)
}

#[inline]
fn write_uleb_std_manual_file(fields: &[UlebField], path: &Path) {
    let file = File::create(path).expect("LEB128 std manual output file should be created");
    let mut writer = BufWriter::new(file);

    for field in fields {
        match *field {
            UlebField::U8(value) => write_uleb_std_manual(&mut writer, u128::from(value)).unwrap(),
            UlebField::U16(value) => write_uleb_std_manual(&mut writer, u128::from(value)).unwrap(),
            UlebField::U32(value) => write_uleb_std_manual(&mut writer, u128::from(value)).unwrap(),
            UlebField::U64(value) => write_uleb_std_manual(&mut writer, u128::from(value)).unwrap(),
            UlebField::Usize(value) => write_uleb_std_manual(&mut writer, value as u128).unwrap(),
            UlebField::U128(value) => write_uleb_std_manual(&mut writer, value).unwrap(),
        }
    }

    Write::flush(&mut writer).expect("LEB128 std manual output file should flush");
}

#[inline]
fn write_uleb_ext_file(fields: &[UlebField], path: &Path) {
    let file = File::create(path).expect("LEB128 ext output file should be created");
    let mut writer = BufWriter::new(file);

    for field in fields {
        match *field {
            UlebField::U8(value) => writer.write_uleb_u8(value).unwrap(),
            UlebField::U16(value) => writer.write_uleb_u16(value).unwrap(),
            UlebField::U32(value) => writer.write_uleb_u32(value).unwrap(),
            UlebField::U64(value) => writer.write_uleb_u64(value).unwrap(),
            UlebField::Usize(value) => writer.write_uleb_usize(value).unwrap(),
            UlebField::U128(value) => writer.write_uleb_u128(value).unwrap(),
        }
    }

    Write::flush(&mut writer).expect("LEB128 ext output file should flush");
}

#[inline]
fn write_uleb_wrapper_file(fields: &[UlebField], path: &Path) {
    let file = File::create(path).expect("LEB128 wrapper output file should be created");
    let buffer = BufWriter::new(file);
    let mut writer = Leb128Writer::new(buffer);

    for field in fields {
        match *field {
            UlebField::U8(value) => writer.write_u8(value).unwrap(),
            UlebField::U16(value) => writer.write_u16(value).unwrap(),
            UlebField::U32(value) => writer.write_u32(value).unwrap(),
            UlebField::U64(value) => writer.write_u64(value).unwrap(),
            UlebField::Usize(value) => writer.write_usize(value).unwrap(),
            UlebField::U128(value) => writer.write_u128(value).unwrap(),
        }
    }

    let mut inner = writer.into_inner();
    Write::flush(&mut inner).expect("LEB128 wrapper output file should flush");
}

#[inline]
fn write_uleb_buffered_file(fields: &[UlebField], path: &Path) {
    let file = File::create(path).expect("LEB128 buffered output file should be created");
    let mut writer = BufferedLeb128Writer::new(file);

    for field in fields {
        match *field {
            UlebField::U8(value) => writer.write_u8(value).unwrap(),
            UlebField::U16(value) => writer.write_u16(value).unwrap(),
            UlebField::U32(value) => writer.write_u32(value).unwrap(),
            UlebField::U64(value) => writer.write_u64(value).unwrap(),
            UlebField::Usize(value) => writer.write_usize(value).unwrap(),
            UlebField::U128(value) => writer.write_u128(value).unwrap(),
        }
    }

    Output::flush(&mut writer).expect("LEB128 buffered output file should flush");
}

#[inline]
fn read_uleb_ext_file<const VALIDATE: bool>(path: &Path, fields: &[UlebField]) {
    let file = File::open(path).expect("LEB128 ext input file should open");
    let mut reader = BufReader::new(file);
    let mut checksum = 0u128;
    for (index, field) in fields.iter().enumerate() {
        let decoded = match *field {
            UlebField::U8(_) => u128::from(reader.read_uleb_u8_non_strict().unwrap()),
            UlebField::U16(_) => u128::from(reader.read_uleb_u16_non_strict().unwrap()),
            UlebField::U32(_) => u128::from(reader.read_uleb_u32_non_strict().unwrap()),
            UlebField::U64(_) => u128::from(reader.read_uleb_u64_non_strict().unwrap()),
            UlebField::Usize(_) => reader.read_uleb_usize_non_strict().unwrap() as u128,
            UlebField::U128(_) => reader.read_uleb_u128_non_strict().unwrap(),
        };
        if VALIDATE {
            assert_eq!(decoded, uleb_field_value(field), "{} field {index}", path.display());
        }
        checksum ^= decoded;
    }
    black_box(checksum);
}
#[inline]
fn read_uleb_std_manual_file<const VALIDATE: bool>(path: &Path, fields: &[UlebField]) {
    let file = File::open(path).expect("LEB128 std manual input file should open");
    let mut reader = BufReader::new(file);
    let mut checksum = 0u128;
    for (index, field) in fields.iter().enumerate() {
        let decoded = match *field {
            UlebField::U8(_) => read_uleb_std_manual(&mut reader, u128::from(u8::MAX)).unwrap(),
            UlebField::U16(_) => read_uleb_std_manual(&mut reader, u128::from(u16::MAX)).unwrap(),
            UlebField::U32(_) => read_uleb_std_manual(&mut reader, u128::from(u32::MAX)).unwrap(),
            UlebField::U64(_) => read_uleb_std_manual(&mut reader, u128::from(u64::MAX)).unwrap(),
            UlebField::Usize(_) => read_uleb_std_manual(&mut reader, usize::MAX as u128).unwrap(),
            UlebField::U128(_) => read_uleb_std_manual(&mut reader, u128::MAX).unwrap(),
        };
        if VALIDATE {
            assert_eq!(decoded, uleb_field_value(field), "{} field {index}", path.display());
        }
        checksum ^= decoded;
    }
    black_box(checksum);
}
#[inline]
fn read_uleb_wrapper_file<const VALIDATE: bool>(path: &Path, fields: &[UlebField]) {
    let file = File::open(path).expect("LEB128 wrapper input file should open");
    let buffer = BufReader::new(file);
    let mut reader = Leb128Reader::<_, NonStrict>::new(buffer);
    let mut checksum = 0u128;
    for (index, field) in fields.iter().enumerate() {
        let decoded = match *field {
            UlebField::U8(_) => u128::from(reader.read_u8_non_strict().unwrap()),
            UlebField::U16(_) => u128::from(reader.read_u16_non_strict().unwrap()),
            UlebField::U32(_) => u128::from(reader.read_u32_non_strict().unwrap()),
            UlebField::U64(_) => u128::from(reader.read_u64_non_strict().unwrap()),
            UlebField::Usize(_) => reader.read_usize_non_strict().unwrap() as u128,
            UlebField::U128(_) => reader.read_u128_non_strict().unwrap(),
        };
        if VALIDATE {
            assert_eq!(decoded, uleb_field_value(field), "{} field {index}", path.display());
        }
        checksum ^= decoded;
    }
    black_box(checksum);
}
#[inline]
fn read_uleb_buffered_file<const VALIDATE: bool>(path: &Path, fields: &[UlebField]) {
    let file = File::open(path).expect("LEB128 buffered input file should open");
    let mut reader = BufferedLeb128Reader::<_, NonStrict>::new(file);
    let mut checksum = 0u128;
    for (index, field) in fields.iter().enumerate() {
        let decoded = match *field {
            UlebField::U8(_) => u128::from(reader.read_u8_non_strict().unwrap()),
            UlebField::U16(_) => u128::from(reader.read_u16_non_strict().unwrap()),
            UlebField::U32(_) => u128::from(reader.read_u32_non_strict().unwrap()),
            UlebField::U64(_) => u128::from(reader.read_u64_non_strict().unwrap()),
            UlebField::Usize(_) => reader.read_usize_non_strict().unwrap() as u128,
            UlebField::U128(_) => reader.read_u128_non_strict().unwrap(),
        };
        if VALIDATE {
            assert_eq!(decoded, uleb_field_value(field), "{} field {index}", path.display());
        }
        checksum ^= decoded;
    }
    black_box(checksum);
}
#[inline]
fn write_zigzag_std_manual_file(fields: &[ZigZagField], path: &Path) {
    let file = File::create(path).expect("ZigZag std manual output file should be created");
    let mut writer = BufWriter::new(file);

    for field in fields {
        let encoded = match *field {
            ZigZagField::I8(value) => zigzag_encode_std_manual(i128::from(value), 7),
            ZigZagField::I16(value) => zigzag_encode_std_manual(i128::from(value), 15),
            ZigZagField::I32(value) => zigzag_encode_std_manual(i128::from(value), 31),
            ZigZagField::I64(value) => zigzag_encode_std_manual(i128::from(value), 63),
            ZigZagField::Isize(value) => zigzag_encode_std_manual(value as i128, isize::BITS - 1),
            ZigZagField::I128(value) => zigzag_encode_std_manual(value, 127),
        };
        write_uleb_std_manual(&mut writer, encoded).unwrap();
    }

    Write::flush(&mut writer).expect("ZigZag std manual output file should flush");
}

#[inline]
fn write_zigzag_ext_file(fields: &[ZigZagField], path: &Path) {
    let file = File::create(path).expect("ZigZag ext output file should be created");
    let mut writer = BufWriter::new(file);

    for field in fields {
        match *field {
            ZigZagField::I8(value) => writer.write_zig_zag_i8(value).unwrap(),
            ZigZagField::I16(value) => writer.write_zig_zag_i16(value).unwrap(),
            ZigZagField::I32(value) => writer.write_zig_zag_i32(value).unwrap(),
            ZigZagField::I64(value) => writer.write_zig_zag_i64(value).unwrap(),
            ZigZagField::Isize(value) => writer.write_zig_zag_isize(value).unwrap(),
            ZigZagField::I128(value) => writer.write_zig_zag_i128(value).unwrap(),
        }
    }

    Write::flush(&mut writer).expect("ZigZag ext output file should flush");
}

#[inline]
fn write_zigzag_wrapper_file(fields: &[ZigZagField], path: &Path) {
    let file = File::create(path).expect("ZigZag wrapper output file should be created");
    let buffer = BufWriter::new(file);
    let mut writer = ZigZagWriter::new(buffer);

    for field in fields {
        match *field {
            ZigZagField::I8(value) => writer.write_i8(value).unwrap(),
            ZigZagField::I16(value) => writer.write_i16(value).unwrap(),
            ZigZagField::I32(value) => writer.write_i32(value).unwrap(),
            ZigZagField::I64(value) => writer.write_i64(value).unwrap(),
            ZigZagField::Isize(value) => writer.write_isize(value).unwrap(),
            ZigZagField::I128(value) => writer.write_i128(value).unwrap(),
        }
    }

    let mut inner = writer.into_inner();
    Write::flush(&mut inner).expect("ZigZag wrapper output file should flush");
}

#[inline]
fn write_zigzag_buffered_file(fields: &[ZigZagField], path: &Path) {
    let file = File::create(path).expect("ZigZag buffered output file should be created");
    let mut writer = BufferedZigZagWriter::new(file);

    for field in fields {
        match *field {
            ZigZagField::I8(value) => writer.write_i8(value).unwrap(),
            ZigZagField::I16(value) => writer.write_i16(value).unwrap(),
            ZigZagField::I32(value) => writer.write_i32(value).unwrap(),
            ZigZagField::I64(value) => writer.write_i64(value).unwrap(),
            ZigZagField::Isize(value) => writer.write_isize(value).unwrap(),
            ZigZagField::I128(value) => writer.write_i128(value).unwrap(),
        }
    }

    Output::flush(&mut writer).expect("ZigZag buffered output file should flush");
}

#[inline]
fn read_zigzag_ext_file<const VALIDATE: bool>(path: &Path, fields: &[ZigZagField]) {
    let file = File::open(path).expect("ZigZag ext input file should open");
    let mut reader = BufReader::new(file);
    let mut checksum = 0i128;

    for (index, field) in fields.iter().enumerate() {
        let decoded = match *field {
            ZigZagField::I8(_) => i128::from(reader.read_zig_zag_i8_non_strict().unwrap()),
            ZigZagField::I16(_) => i128::from(reader.read_zig_zag_i16_non_strict().unwrap()),
            ZigZagField::I32(_) => i128::from(reader.read_zig_zag_i32_non_strict().unwrap()),
            ZigZagField::I64(_) => i128::from(reader.read_zig_zag_i64_non_strict().unwrap()),
            ZigZagField::Isize(_) => reader.read_zig_zag_isize_non_strict().unwrap() as i128,
            ZigZagField::I128(_) => reader.read_zig_zag_i128_non_strict().unwrap(),
        };
        if VALIDATE {
            assert_eq!(decoded, zigzag_field_value(field), "{} field {index}", path.display());
        }
        checksum ^= decoded;
    }

    black_box(checksum);
}

#[inline]
fn read_zigzag_std_manual_file<const VALIDATE: bool>(path: &Path, fields: &[ZigZagField]) {
    let file = File::open(path).expect("ZigZag std manual input file should open");
    let mut reader = BufReader::new(file);
    let mut checksum = 0i128;

    for (index, field) in fields.iter().enumerate() {
        let decoded = match *field {
            ZigZagField::I8(_) => {
                zigzag_decode_std_manual(read_uleb_std_manual(&mut reader, u128::from(u8::MAX)).unwrap())
            }
            ZigZagField::I16(_) => {
                zigzag_decode_std_manual(read_uleb_std_manual(&mut reader, u128::from(u16::MAX)).unwrap())
            }
            ZigZagField::I32(_) => {
                zigzag_decode_std_manual(read_uleb_std_manual(&mut reader, u128::from(u32::MAX)).unwrap())
            }
            ZigZagField::I64(_) => {
                zigzag_decode_std_manual(read_uleb_std_manual(&mut reader, u128::from(u64::MAX)).unwrap())
            }
            ZigZagField::Isize(_) => {
                zigzag_decode_std_manual(read_uleb_std_manual(&mut reader, usize::MAX as u128).unwrap())
            }
            ZigZagField::I128(_) => zigzag_decode_std_manual(read_uleb_std_manual(&mut reader, u128::MAX).unwrap()),
        };
        if VALIDATE {
            assert_eq!(decoded, zigzag_field_value(field), "{} field {index}", path.display());
        }
        checksum ^= decoded;
    }

    black_box(checksum);
}

#[inline]
fn read_zigzag_wrapper_file<const VALIDATE: bool>(path: &Path, fields: &[ZigZagField]) {
    let file = File::open(path).expect("ZigZag wrapper input file should open");
    let buffer = BufReader::new(file);
    let mut reader = ZigZagReader::<_, NonStrict>::new(buffer);
    let mut checksum = 0i128;

    for (index, field) in fields.iter().enumerate() {
        let decoded = match *field {
            ZigZagField::I8(_) => i128::from(reader.read_i8_non_strict().unwrap()),
            ZigZagField::I16(_) => i128::from(reader.read_i16_non_strict().unwrap()),
            ZigZagField::I32(_) => i128::from(reader.read_i32_non_strict().unwrap()),
            ZigZagField::I64(_) => i128::from(reader.read_i64_non_strict().unwrap()),
            ZigZagField::Isize(_) => reader.read_isize_non_strict().unwrap() as i128,
            ZigZagField::I128(_) => reader.read_i128_non_strict().unwrap(),
        };
        if VALIDATE {
            assert_eq!(decoded, zigzag_field_value(field), "{} field {index}", path.display());
        }
        checksum ^= decoded;
    }

    black_box(checksum);
}

#[inline]
fn read_zigzag_buffered_file<const VALIDATE: bool>(path: &Path, fields: &[ZigZagField]) {
    let file = File::open(path).expect("ZigZag buffered input file should open");
    let mut reader = BufferedZigZagReader::<_, NonStrict>::new(file);
    let mut checksum = 0i128;

    for (index, field) in fields.iter().enumerate() {
        let decoded = match *field {
            ZigZagField::I8(_) => i128::from(reader.read_i8_non_strict().unwrap()),
            ZigZagField::I16(_) => i128::from(reader.read_i16_non_strict().unwrap()),
            ZigZagField::I32(_) => i128::from(reader.read_i32_non_strict().unwrap()),
            ZigZagField::I64(_) => i128::from(reader.read_i64_non_strict().unwrap()),
            ZigZagField::Isize(_) => reader.read_isize_non_strict().unwrap() as i128,
            ZigZagField::I128(_) => reader.read_i128_non_strict().unwrap(),
        };
        if VALIDATE {
            assert_eq!(decoded, zigzag_field_value(field), "{} field {index}", path.display());
        }
        checksum ^= decoded;
    }

    black_box(checksum);
}

fn bench_micro_binary_pipeline(c: &mut Criterion) {
    let values = build_micro_values();
    let ext_bytes = write_micro_values_ext(&values);
    let wrapper_bytes = write_micro_values_wrapper(&values);
    let buffered_bytes = write_micro_values_buffered(&values);
    let expected_digest = values_digest(values.iter().copied());

    assert_eq!(ext_bytes, wrapper_bytes);
    assert_eq!(ext_bytes, buffered_bytes);
    assert_eq!(expected_digest, read_micro_values_ext(&ext_bytes));
    assert_eq!(expected_digest, read_micro_values_wrapper(&ext_bytes));
    assert_eq!(expected_digest, read_micro_values_buffered(&ext_bytes));

    let bytes_processed = (MICRO_VALUE_COUNT * size_of::<u64>()) as u64;
    let mut group = c.benchmark_group("micro_binary_pipeline");
    group.throughput(Throughput::Bytes(bytes_processed));

    group.bench_function("ext_write_u64", |b| {
        b.iter(|| black_box(write_micro_values_ext(black_box(&values))))
    });
    group.bench_function("wrapper_write_u64", |b| {
        b.iter(|| black_box(write_micro_values_wrapper(black_box(&values))))
    });
    group.bench_function("buffered_write_u64", |b| {
        b.iter(|| black_box(write_micro_values_buffered(black_box(&values))))
    });
    group.bench_function("ext_read_u64", |b| {
        b.iter(|| black_box(read_micro_values_ext(black_box(&ext_bytes))))
    });
    group.bench_function("wrapper_read_u64", |b| {
        b.iter(|| black_box(read_micro_values_wrapper(black_box(&ext_bytes))))
    });
    group.bench_function("buffered_read_u64", |b| {
        b.iter(|| black_box(read_micro_values_buffered(black_box(&ext_bytes))))
    });
    group.finish();
}

fn bench_prod_binary_pipeline(c: &mut Criterion) {
    let records = build_records();
    let files = BenchmarkFiles::new();
    let wrapper_source_path = files.path("binary-wrapper-source.bin");
    let ext_source_path = files.path("binary-ext-source.bin");
    let std_native_source_path = files.path("binary-std-native-source.bin");
    let buffered_source_path = files.path("binary-buffered-source.bin");
    let ext_write_path = files.path("binary-ext-write.bin");
    let std_native_write_path = files.path("binary-std-native-write.bin");
    let wrapper_write_path = files.path("binary-wrapper-write.bin");
    let buffered_write_path = files.path("binary-buffered-write.bin");

    write_records_wrapper_file(&records, &wrapper_source_path);
    write_records_ext_file(&records, &ext_source_path);
    write_records_std_native_file(&records, &std_native_source_path);
    write_records_buffered_file(&records, &buffered_source_path);
    assert_eq!(
        fs::read(&wrapper_source_path).expect("binary wrapper source should be readable"),
        fs::read(&ext_source_path).expect("binary ext source should be readable")
    );
    assert_eq!(
        fs::read(&wrapper_source_path).expect("binary wrapper source should be readable"),
        fs::read(&std_native_source_path).expect("binary std native source should be readable")
    );
    assert_eq!(
        fs::read(&wrapper_source_path).expect("binary wrapper source should be readable"),
        fs::read(&buffered_source_path).expect("binary buffered source should be readable")
    );
    read_records_wrapper_file::<true>(&wrapper_source_path, &records);
    read_records_ext_file::<true>(&wrapper_source_path, &records);
    read_records_std_native_file::<true>(&wrapper_source_path, &records);
    read_records_buffered_file::<true>(&wrapper_source_path, &records);
    let bytes_processed = (BINARY_BATCH * BINARY_REPEAT * BINARY_RECORD_BYTES) as u64;

    let mut group = c.benchmark_group("prod_binary_pipeline");
    group.warm_up_time(Duration::from_secs(2));
    group.measurement_time(Duration::from_secs(8));
    group.sample_size(12);
    group.throughput(Throughput::Bytes(bytes_processed));

    group.bench_function(BenchmarkId::from_parameter("ext_write_record_batch"), |b| {
        b.iter(|| {
            for _ in 0..BINARY_REPEAT {
                write_records_ext_file(&records, &ext_write_path);
                black_box(BINARY_BATCH * BINARY_RECORD_BYTES);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("std_native_write_record_batch"), |b| {
        b.iter(|| {
            for _ in 0..BINARY_REPEAT {
                write_records_std_native_file(&records, &std_native_write_path);
                black_box(BINARY_BATCH * BINARY_RECORD_BYTES);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("wrapper_write_record_batch"), |b| {
        b.iter(|| {
            for _ in 0..BINARY_REPEAT {
                write_records_wrapper_file(&records, &wrapper_write_path);
                black_box(BINARY_BATCH * BINARY_RECORD_BYTES);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("buffered_write_record_batch"), |b| {
        b.iter(|| {
            for _ in 0..BINARY_REPEAT {
                write_records_buffered_file(&records, &buffered_write_path);
                black_box(BINARY_BATCH * BINARY_RECORD_BYTES);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("ext_read_record_batch"), |b| {
        b.iter(|| {
            for _ in 0..BINARY_REPEAT {
                read_records_ext_file::<false>(&wrapper_source_path, &[]);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("std_native_read_record_batch"), |b| {
        b.iter(|| {
            for _ in 0..BINARY_REPEAT {
                read_records_std_native_file::<false>(&wrapper_source_path, &[]);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("wrapper_read_record_batch"), |b| {
        b.iter(|| {
            for _ in 0..BINARY_REPEAT {
                read_records_wrapper_file::<false>(&wrapper_source_path, &[]);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("buffered_read_record_batch"), |b| {
        b.iter(|| {
            for _ in 0..BINARY_REPEAT {
                read_records_buffered_file::<false>(&wrapper_source_path, &[]);
            }
        })
    });

    group.finish();
}

fn bench_prod_varints(c: &mut Criterion) {
    let fields = build_uleb_fields();
    let files = BenchmarkFiles::new();
    let ext_source_path = files.path("uleb-ext-source.bin");
    let std_manual_source_path = files.path("uleb-std-manual-source.bin");
    let wrapper_source_path = files.path("uleb-wrapper-source.bin");
    let buffered_source_path = files.path("uleb-buffered-source.bin");
    let ext_write_path = files.path("uleb-ext-write.bin");
    let std_manual_write_path = files.path("uleb-std-manual-write.bin");
    let wrapper_write_path = files.path("uleb-wrapper-write.bin");
    let buffered_write_path = files.path("uleb-buffered-write.bin");

    write_uleb_ext_file(&fields, &ext_source_path);
    write_uleb_std_manual_file(&fields, &std_manual_source_path);
    write_uleb_wrapper_file(&fields, &wrapper_source_path);
    write_uleb_buffered_file(&fields, &buffered_source_path);
    let encoded = fs::read(&ext_source_path).expect("LEB128 ext source should be readable");
    assert_eq!(
        encoded,
        fs::read(&std_manual_source_path).expect("LEB128 std manual source should be readable")
    );
    assert_eq!(
        encoded,
        fs::read(&wrapper_source_path).expect("LEB128 wrapper source should be readable")
    );
    assert_eq!(
        encoded,
        fs::read(&buffered_source_path).expect("LEB128 buffered source should be readable")
    );
    read_uleb_ext_file::<true>(&ext_source_path, &fields);
    read_uleb_std_manual_file::<true>(&ext_source_path, &fields);
    read_uleb_wrapper_file::<true>(&ext_source_path, &fields);
    read_uleb_buffered_file::<true>(&ext_source_path, &fields);
    let bytes_processed = (encoded.len() * VARINT_REPEAT) as u64;

    let mut group = c.benchmark_group("prod_varints");
    group.warm_up_time(Duration::from_secs(2));
    group.measurement_time(Duration::from_secs(8));
    group.sample_size(12);
    group.throughput(Throughput::Bytes(bytes_processed));

    group.bench_function(BenchmarkId::from_parameter("ext_leb128_write_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                write_uleb_ext_file(&fields, &ext_write_path);
                black_box(encoded.len());
            }
        })
    });

    group.bench_function(
        BenchmarkId::from_parameter("std_manual_leb128_write_mixed_batch"),
        |b| {
            b.iter(|| {
                for _ in 0..VARINT_REPEAT {
                    write_uleb_std_manual_file(&fields, &std_manual_write_path);
                    black_box(encoded.len());
                }
            })
        },
    );

    group.bench_function(BenchmarkId::from_parameter("wrapper_leb128_write_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                write_uleb_wrapper_file(&fields, &wrapper_write_path);
                black_box(encoded.len());
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("buffered_leb128_write_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                write_uleb_buffered_file(&fields, &buffered_write_path);
                black_box(encoded.len());
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("ext_leb128_read_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                read_uleb_ext_file::<false>(&ext_source_path, &fields);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("std_manual_leb128_read_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                read_uleb_std_manual_file::<false>(&ext_source_path, &fields);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("wrapper_leb128_read_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                read_uleb_wrapper_file::<false>(&ext_source_path, &fields);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("buffered_leb128_read_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                read_uleb_buffered_file::<false>(&ext_source_path, &fields);
            }
        })
    });

    group.finish();
}

fn bench_prod_signed_varints(c: &mut Criterion) {
    let fields = build_zigzag_fields();
    let files = BenchmarkFiles::new();
    let ext_source_path = files.path("zigzag-ext-source.bin");
    let std_manual_source_path = files.path("zigzag-std-manual-source.bin");
    let wrapper_source_path = files.path("zigzag-wrapper-source.bin");
    let buffered_source_path = files.path("zigzag-buffered-source.bin");
    let ext_write_path = files.path("zigzag-ext-write.bin");
    let std_manual_write_path = files.path("zigzag-std-manual-write.bin");
    let wrapper_write_path = files.path("zigzag-wrapper-write.bin");
    let buffered_write_path = files.path("zigzag-buffered-write.bin");

    write_zigzag_ext_file(&fields, &ext_source_path);
    write_zigzag_std_manual_file(&fields, &std_manual_source_path);
    write_zigzag_wrapper_file(&fields, &wrapper_source_path);
    write_zigzag_buffered_file(&fields, &buffered_source_path);
    let encoded = fs::read(&ext_source_path).expect("ZigZag ext source should be readable");
    assert_eq!(
        encoded,
        fs::read(&std_manual_source_path).expect("ZigZag std manual source should be readable")
    );
    assert_eq!(
        encoded,
        fs::read(&wrapper_source_path).expect("ZigZag wrapper source should be readable")
    );
    assert_eq!(
        encoded,
        fs::read(&buffered_source_path).expect("ZigZag buffered source should be readable")
    );
    read_zigzag_ext_file::<true>(&ext_source_path, &fields);
    read_zigzag_std_manual_file::<true>(&ext_source_path, &fields);
    read_zigzag_wrapper_file::<true>(&ext_source_path, &fields);
    read_zigzag_buffered_file::<true>(&ext_source_path, &fields);
    let bytes_processed = (encoded.len() * VARINT_REPEAT) as u64;

    let mut group = c.benchmark_group("prod_signed_varints");
    group.warm_up_time(Duration::from_secs(2));
    group.measurement_time(Duration::from_secs(8));
    group.sample_size(12);
    group.throughput(Throughput::Bytes(bytes_processed));

    group.bench_function(BenchmarkId::from_parameter("ext_zigzag_write_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                write_zigzag_ext_file(&fields, &ext_write_path);
                black_box(encoded.len());
            }
        })
    });

    group.bench_function(
        BenchmarkId::from_parameter("std_manual_zigzag_write_mixed_batch"),
        |b| {
            b.iter(|| {
                for _ in 0..VARINT_REPEAT {
                    write_zigzag_std_manual_file(&fields, &std_manual_write_path);
                    black_box(encoded.len());
                }
            })
        },
    );

    group.bench_function(BenchmarkId::from_parameter("wrapper_zigzag_write_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                write_zigzag_wrapper_file(&fields, &wrapper_write_path);
                black_box(encoded.len());
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("buffered_zigzag_write_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                write_zigzag_buffered_file(&fields, &buffered_write_path);
                black_box(encoded.len());
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("ext_zigzag_read_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                read_zigzag_ext_file::<false>(&ext_source_path, &fields);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("std_manual_zigzag_read_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                read_zigzag_std_manual_file::<false>(&ext_source_path, &fields);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("wrapper_zigzag_read_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                read_zigzag_wrapper_file::<false>(&ext_source_path, &fields);
            }
        })
    });

    group.bench_function(BenchmarkId::from_parameter("buffered_zigzag_read_mixed_batch"), |b| {
        b.iter(|| {
            for _ in 0..VARINT_REPEAT {
                read_zigzag_buffered_file::<false>(&ext_source_path, &fields);
            }
        })
    });

    group.finish();
}

#[derive(Clone)]
enum MixedBinaryField {
    U8(u8),
    I32(i32),
    U64(u64),
    String(String),
}

fn build_mixed_binary_fields() -> Vec<MixedBinaryField> {
    let mut random = PseudoRng::new(0x5EED_CAFE_1234_5678);
    (0..MIXED_FIELD_COUNT)
        .map(|index| match random.next_u64() % 4 {
            0 => MixedBinaryField::U8(random.next_u64() as u8),
            1 => MixedBinaryField::I32(random.next_u64() as i32),
            2 => MixedBinaryField::U64(random.next_u64()),
            _ => MixedBinaryField::String(format!("记录-{index}-{}", random.next_u64())),
        })
        .collect()
}

fn write_mixed_ext<W: Output<Item = u8>>(mut output: W, fields: &[MixedBinaryField]) {
    for field in fields {
        match field {
            MixedBinaryField::U8(value) => output.write_u8(*value).unwrap(),
            MixedBinaryField::I32(value) => output.write_i32_le(*value).unwrap(),
            MixedBinaryField::U64(value) => output.write_u64_le(*value).unwrap(),
            MixedBinaryField::String(value) => output
                .write_string_with_u16_len(value, ByteOrder::LittleEndian)
                .unwrap(),
        }
    }
    Output::flush(&mut output).unwrap();
}

fn write_mixed_buffered(path: &Path, fields: &[MixedBinaryField]) {
    let file = File::create(path).unwrap();
    let mut output = BufferedBinaryWriter::<_, LittleEndian>::new(file);
    for field in fields {
        match field {
            MixedBinaryField::U8(value) => output.write_u8(*value).unwrap(),
            MixedBinaryField::I32(value) => output.write_i32(*value).unwrap(),
            MixedBinaryField::U64(value) => output.write_u64(*value).unwrap(),
            MixedBinaryField::String(value) => output.write_string_with_u16_len(value).unwrap(),
        }
    }
    Output::flush(&mut output).unwrap();
}

fn read_mixed_ext<R: Input<Item = u8>, const VALIDATE: bool>(mut input: R, fields: &[MixedBinaryField]) -> u64 {
    let mut digest = 0_u64;
    for (index, field) in fields.iter().enumerate() {
        digest ^= match field {
            MixedBinaryField::U8(expected) => {
                let decoded = input.read_u8().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: u8");
                }
                u64::from(decoded)
            }
            MixedBinaryField::I32(expected) => {
                let decoded = input.read_i32_le().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: i32");
                }
                decoded as u64
            }
            MixedBinaryField::U64(expected) => {
                let decoded = input.read_u64_le().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: u64");
                }
                decoded
            }
            MixedBinaryField::String(expected) => {
                let decoded = input.read_string_with_u16_len(ByteOrder::LittleEndian, 1024).unwrap();
                if VALIDATE {
                    assert_eq!(expected.as_bytes(), decoded.as_bytes(), "field {index}: string");
                }
                decoded.len() as u64
            }
        };
    }
    if VALIDATE {
        let mut trailing = [0_u8; 1];
        assert_eq!(
            0,
            Input::read(&mut input, &mut trailing).unwrap(),
            "unexpected trailing bytes"
        );
    }
    digest
}

fn read_mixed_reusing_payload<R, const VALIDATE: bool>(mut input: R, fields: &[MixedBinaryField]) -> u64
where
    R: Input<Item = u8> + BinaryReadExt + StringReadExt,
{
    let mut payload = Vec::with_capacity(1024);
    let mut digest = 0_u64;
    for (index, field) in fields.iter().enumerate() {
        digest ^= match field {
            MixedBinaryField::U8(expected) => {
                let decoded = input.read_u8().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: u8");
                }
                u64::from(decoded)
            }
            MixedBinaryField::I32(expected) => {
                let decoded = input.read_i32_le().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: i32");
                }
                decoded as u64
            }
            MixedBinaryField::U64(expected) => {
                let decoded = input.read_u64_le().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: u64");
                }
                decoded
            }
            MixedBinaryField::String(expected) => {
                let len = usize::from(input.read_u16_le().unwrap());
                input.read_utf8_payload_into(&mut payload, len, 1024).unwrap();
                if VALIDATE {
                    assert_eq!(expected.as_bytes(), payload.as_slice(), "field {index}: string");
                }
                payload.len() as u64
            }
        };
    }
    if VALIDATE {
        let mut trailing = [0_u8; 1];
        assert_eq!(
            0,
            Input::read(&mut input, &mut trailing).unwrap(),
            "unexpected trailing bytes"
        );
    }
    digest
}

fn read_mixed_buffered<const VALIDATE: bool>(path: &Path, fields: &[MixedBinaryField]) -> u64 {
    let file = File::open(path).unwrap();
    let mut input = BufferedBinaryReader::<_, LittleEndian>::new(file);
    let mut digest = 0_u64;
    for (index, field) in fields.iter().enumerate() {
        digest ^= match field {
            MixedBinaryField::U8(expected) => {
                let decoded = input.read_u8().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: u8");
                }
                u64::from(decoded)
            }
            MixedBinaryField::I32(expected) => {
                let decoded = input.read_i32().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: i32");
                }
                decoded as u64
            }
            MixedBinaryField::U64(expected) => {
                let decoded = input.read_u64().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: u64");
                }
                decoded
            }
            MixedBinaryField::String(expected) => {
                let decoded = input.read_string_with_u16_len(1024).unwrap();
                if VALIDATE {
                    assert_eq!(expected.as_bytes(), decoded.as_bytes(), "field {index}: string");
                }
                decoded.len() as u64
            }
        };
    }
    if VALIDATE {
        let mut trailing = [0_u8; 1];
        assert_eq!(
            0,
            Input::read(&mut input, &mut trailing).unwrap(),
            "unexpected trailing bytes"
        );
    }
    digest
}

fn read_mixed_buffered_reusing_payload<R, const VALIDATE: bool>(
    mut input: BufferedBinaryReader<R, LittleEndian>,
    fields: &[MixedBinaryField],
) -> u64
where
    R: ByteInput,
{
    let mut payload = Vec::with_capacity(1024);
    let mut digest = 0_u64;
    for (index, field) in fields.iter().enumerate() {
        digest ^= match field {
            MixedBinaryField::U8(expected) => {
                let decoded = input.read_u8().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: u8");
                }
                u64::from(decoded)
            }
            MixedBinaryField::I32(expected) => {
                let decoded = input.read_i32().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: i32");
                }
                decoded as u64
            }
            MixedBinaryField::U64(expected) => {
                let decoded = input.read_u64().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: u64");
                }
                decoded
            }
            MixedBinaryField::String(expected) => {
                let len = usize::from(input.read_u16().unwrap());
                input.read_utf8_payload_into(&mut payload, len, 1024).unwrap();
                if VALIDATE {
                    assert_eq!(expected.as_bytes(), payload.as_slice(), "field {index}: string");
                }
                payload.len() as u64
            }
        };
    }
    if VALIDATE {
        let mut trailing = [0_u8; 1];
        assert_eq!(
            0,
            Input::read(&mut input, &mut trailing).unwrap(),
            "unexpected trailing bytes"
        );
    }
    digest
}

fn write_mixed_ext_memory(fields: &[MixedBinaryField]) -> Vec<u8> {
    let mut output = Vec::new();
    write_mixed_ext(&mut output, fields);
    output
}

fn write_mixed_buffered_memory(fields: &[MixedBinaryField]) -> Vec<u8> {
    let mut output = BufferedBinaryWriter::<_, LittleEndian>::new(Vec::new());
    for field in fields {
        match field {
            MixedBinaryField::U8(value) => output.write_u8(*value).unwrap(),
            MixedBinaryField::I32(value) => output.write_i32(*value).unwrap(),
            MixedBinaryField::U64(value) => output.write_u64(*value).unwrap(),
            MixedBinaryField::String(value) => output.write_string_with_u16_len(value).unwrap(),
        }
    }
    Output::flush(&mut output).unwrap();
    let (bytes, pending) = output.into_parts();
    assert!(
        matches!(pending, BufferedOutputRecovery::Pending(buffer) if buffer.readable().is_empty()),
        "flushed writer retained bytes or entered an indeterminate state"
    );
    bytes
}

fn read_mixed_ext_memory<const VALIDATE: bool>(bytes: &[u8], fields: &[MixedBinaryField]) -> u64 {
    read_mixed_ext::<_, VALIDATE>(Cursor::new(bytes), fields)
}

fn read_mixed_buffered_memory<const VALIDATE: bool>(bytes: &[u8], fields: &[MixedBinaryField]) -> u64 {
    let mut input = BufferedBinaryReader::<_, LittleEndian>::new(Cursor::new(bytes));
    let mut digest = 0_u64;
    for (index, field) in fields.iter().enumerate() {
        digest ^= match field {
            MixedBinaryField::U8(expected) => {
                let decoded = input.read_u8().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: u8");
                }
                u64::from(decoded)
            }
            MixedBinaryField::I32(expected) => {
                let decoded = input.read_i32().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: i32");
                }
                decoded as u64
            }
            MixedBinaryField::U64(expected) => {
                let decoded = input.read_u64().unwrap();
                if VALIDATE {
                    assert_eq!(*expected, decoded, "field {index}: u64");
                }
                decoded
            }
            MixedBinaryField::String(expected) => {
                let decoded = input.read_string_with_u16_len(1024).unwrap();
                if VALIDATE {
                    assert_eq!(expected.as_bytes(), decoded.as_bytes(), "field {index}: string");
                }
                decoded.len() as u64
            }
        };
    }
    if VALIDATE {
        let mut trailing = [0_u8; 1];
        assert_eq!(
            0,
            Input::read(&mut input, &mut trailing).unwrap(),
            "unexpected trailing bytes"
        );
    }
    digest
}

fn read_mixed_reusing_payload_memory<const VALIDATE: bool>(bytes: &[u8], fields: &[MixedBinaryField]) -> u64 {
    read_mixed_reusing_payload::<_, VALIDATE>(Cursor::new(bytes), fields)
}

fn read_mixed_buffered_reusing_payload_memory<const VALIDATE: bool>(bytes: &[u8], fields: &[MixedBinaryField]) -> u64 {
    let input = BufferedBinaryReader::<_, LittleEndian>::new(Cursor::new(bytes));
    read_mixed_buffered_reusing_payload::<_, VALIDATE>(input, fields)
}

fn bench_memory_mixed_binary_pipeline(c: &mut Criterion) {
    let fields = build_mixed_binary_fields();
    let extension_bytes = write_mixed_ext_memory(&fields);
    let buffered_bytes = write_mixed_buffered_memory(&fields);
    assert_eq!(extension_bytes, buffered_bytes);
    let expected = read_mixed_ext_memory::<true>(&extension_bytes, &fields);
    assert_eq!(expected, read_mixed_buffered_memory::<true>(&buffered_bytes, &fields));
    assert_eq!(
        expected,
        read_mixed_reusing_payload_memory::<true>(&extension_bytes, &fields)
    );
    assert_eq!(
        expected,
        read_mixed_buffered_reusing_payload_memory::<true>(&buffered_bytes, &fields)
    );

    let mut group = c.benchmark_group("memory_mixed_binary_pipeline");
    group.throughput(Throughput::Elements(MIXED_FIELD_COUNT as u64));
    group.bench_function("extension_write", |b| {
        b.iter(|| black_box(write_mixed_ext_memory(black_box(&fields))))
    });
    group.bench_function("buffered_write", |b| {
        b.iter(|| black_box(write_mixed_buffered_memory(black_box(&fields))))
    });
    group.bench_function("extension_read", |b| {
        b.iter(|| {
            black_box(read_mixed_ext_memory::<false>(
                black_box(&extension_bytes),
                black_box(&fields),
            ))
        })
    });
    group.bench_function("extension_read_reuse", |b| {
        b.iter(|| {
            black_box(read_mixed_reusing_payload_memory::<false>(
                black_box(&extension_bytes),
                black_box(&fields),
            ))
        })
    });
    group.bench_function("buffered_read", |b| {
        b.iter(|| {
            black_box(read_mixed_buffered_memory::<false>(
                black_box(&buffered_bytes),
                black_box(&fields),
            ))
        })
    });
    group.bench_function("buffered_read_reuse", |b| {
        b.iter(|| {
            black_box(read_mixed_buffered_reusing_payload_memory::<false>(
                black_box(&buffered_bytes),
                black_box(&fields),
            ))
        })
    });
    group.finish();
}

fn bench_prod_mixed_binary_pipeline(c: &mut Criterion) {
    let fields = build_mixed_binary_fields();
    let files = BenchmarkFiles::new();
    let raw_path = files.path("mixed-raw.bin");
    let buffered_path = files.path("mixed-buffered.bin");
    write_mixed_ext(File::create(&raw_path).unwrap(), &fields);
    write_mixed_buffered(&buffered_path, &fields);
    assert_eq!(fs::read(&raw_path).unwrap(), fs::read(&buffered_path).unwrap());
    let expected = read_mixed_ext::<_, true>(File::open(&raw_path).unwrap(), &fields);
    assert_eq!(expected, read_mixed_buffered::<true>(&buffered_path, &fields));
    assert_eq!(
        expected,
        read_mixed_ext::<_, true>(BufReader::new(File::open(&raw_path).unwrap()), &fields)
    );
    assert_eq!(
        expected,
        read_mixed_reusing_payload::<_, true>(BufReader::new(File::open(&raw_path).unwrap()), &fields)
    );
    assert_eq!(
        expected,
        read_mixed_buffered_reusing_payload::<_, true>(
            BufferedBinaryReader::<_, LittleEndian>::new(File::open(&buffered_path).unwrap()),
            &fields,
        )
    );

    let mut group = c.benchmark_group("prod_mixed_binary_pipeline");
    group.throughput(Throughput::Elements(MIXED_FIELD_COUNT as u64));
    group.bench_function("ext_raw_write", |b| {
        b.iter(|| write_mixed_ext(File::create(&raw_path).unwrap(), black_box(&fields)))
    });
    group.bench_function("ext_bufwriter_write", |b| {
        b.iter(|| write_mixed_ext(BufWriter::new(File::create(&raw_path).unwrap()), black_box(&fields)))
    });
    group.bench_function("buffered_write", |b| {
        b.iter(|| write_mixed_buffered(&buffered_path, black_box(&fields)))
    });
    group.bench_function("ext_raw_read", |b| {
        b.iter(|| {
            black_box(read_mixed_ext::<_, false>(
                File::open(&raw_path).unwrap(),
                black_box(&fields),
            ))
        })
    });
    group.bench_function("ext_bufreader_read", |b| {
        b.iter(|| {
            black_box(read_mixed_ext::<_, false>(
                BufReader::new(File::open(&raw_path).unwrap()),
                black_box(&fields),
            ))
        })
    });
    group.bench_function("ext_bufreader_read_reuse", |b| {
        b.iter(|| {
            black_box(read_mixed_reusing_payload::<_, false>(
                BufReader::new(File::open(&raw_path).unwrap()),
                black_box(&fields),
            ))
        })
    });
    group.bench_function("buffered_read", |b| {
        b.iter(|| black_box(read_mixed_buffered::<false>(&buffered_path, black_box(&fields))))
    });
    group.bench_function("buffered_read_reuse", |b| {
        b.iter(|| {
            black_box(read_mixed_buffered_reusing_payload::<_, false>(
                BufferedBinaryReader::<_, LittleEndian>::new(File::open(&buffered_path).unwrap()),
                black_box(&fields),
            ))
        })
    });
    group.finish();
}

fn build_async_values() -> Vec<u64> {
    (0..ASYNC_VALUE_COUNT)
        .map(|index| (index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .collect()
}

fn write_async_values_ext(values: &[u64]) -> std::io::Result<Vec<u8>> {
    let mut output = ReadyAsyncOutput::new(3);
    run_ready_async(async {
        for &value in values {
            output.write_u64_le_async(value).await.map_err(std::io::Error::other)?;
        }
        output.flush_async().await.map_err(std::io::Error::other)
    })?;
    Ok(output.into_inner())
}

fn write_async_values_buffered(values: &[u64]) -> std::io::Result<Vec<u8>> {
    let mut output = AsyncBufferedOutput::with_capacity(ReadyAsyncOutput::new(3), 8 * 1024);
    run_ready_async(async {
        for &value in values {
            output.write_u64_le_async(value).await.map_err(std::io::Error::other)?;
        }
        output.flush_async().await.map_err(std::io::Error::other)
    })?;
    let (inner, pending) = output.into_parts();
    debug_assert!(matches!(pending, qubit_io::BufferedOutputRecovery::Pending(buffer) if buffer.is_empty()));
    Ok(inner.into_inner())
}

fn read_async_values_ext(bytes: &[u8]) -> std::io::Result<u64> {
    let mut input = ReadyAsyncInput::new(bytes, 3);
    run_ready_async(async {
        let mut checksum = 0_u64;
        for _ in 0..ASYNC_VALUE_COUNT {
            checksum ^= input.read_u64_le_async().await?;
        }
        Ok(checksum)
    })
}

fn read_async_values_buffered(bytes: &[u8]) -> std::io::Result<u64> {
    let mut input = AsyncBufferedInput::with_capacity(ReadyAsyncInput::new(bytes, 3), 8 * 1024);
    run_ready_async(async {
        let mut checksum = 0_u64;
        for _ in 0..ASYNC_VALUE_COUNT {
            checksum ^= input.read_u64_le_async().await?;
        }
        Ok(checksum)
    })
}

fn bench_async_binary_pipeline(c: &mut Criterion) {
    let values = build_async_values();
    let ext_bytes = write_async_values_ext(&values).unwrap();
    let buffered_bytes = write_async_values_buffered(&values).unwrap();
    let expected = values.iter().copied().fold(0_u64, |checksum, value| checksum ^ value);
    assert_eq!(ext_bytes, buffered_bytes);
    assert_eq!(expected, read_async_values_ext(&ext_bytes).unwrap());
    assert_eq!(expected, read_async_values_buffered(&ext_bytes).unwrap());

    let mut group = c.benchmark_group("async_binary_pipeline");
    group.throughput(Throughput::Elements(ASYNC_VALUE_COUNT as u64));
    group.bench_function("ext_write_u64", |b| {
        b.iter(|| write_async_values_ext(black_box(&values)).unwrap())
    });
    group.bench_function("buffered_write_u64", |b| {
        b.iter(|| write_async_values_buffered(black_box(&values)).unwrap())
    });
    group.bench_function("ext_read_u64", |b| {
        b.iter(|| black_box(read_async_values_ext(black_box(&ext_bytes))))
    });
    group.bench_function("buffered_read_u64", |b| {
        b.iter(|| black_box(read_async_values_buffered(black_box(&ext_bytes))))
    });
    group.finish();
}

fn bench_selected_stream_group(c: &mut Criterion) {
    let Some(group) = selected_stream_bench_group() else {
        return;
    };

    match group {
        StreamBenchGroup::MicroBinaryPipeline => bench_micro_binary_pipeline(c),
        StreamBenchGroup::MemoryMixedBinaryPipeline => bench_memory_mixed_binary_pipeline(c),
        StreamBenchGroup::BinaryPipeline => bench_prod_binary_pipeline(c),
        StreamBenchGroup::MixedBinaryPipeline => bench_prod_mixed_binary_pipeline(c),
        StreamBenchGroup::Varints => bench_prod_varints(c),
        StreamBenchGroup::SignedVarints => bench_prod_signed_varints(c),
        StreamBenchGroup::AsyncBinaryPipeline => bench_async_binary_pipeline(c),
    }
}

criterion_group!(benches, bench_selected_stream_group);
criterion_main!(benches);
