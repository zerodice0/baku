#include "bsg_reader.h"

#include <algorithm>
#include <bit>
#include <charconv>
#include <cmath>
#include <cstdlib>
#include <tbb/parallel_for.h>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <limits>
#include <set>

#ifdef _WIN32
#  ifndef NOMINMAX
#    define NOMINMAX
#  endif
#  include <windows.h>
#else
#  include <fcntl.h>
#  include <sys/mman.h>
#  include <sys/stat.h>
#  include <unistd.h>
#endif

#include <blake3.h>

namespace ba
{
static_assert(std::endian::native == std::endian::little && sizeof(float) == 4);

std::string hex(Bytes bytes)
{
  constexpr char digits[] = "0123456789abcdef";
  std::string result;
  for (auto b : bytes) {
    result += digits[b >> 4];
    result += digits[b & 15];
  }
  return result;
}

static Hash hash_parts(std::string_view domain, std::initializer_list<Bytes> parts)
{
  blake3_hasher state;
  blake3_hasher_init(&state);
  blake3_hasher_update(&state, domain.data(), domain.size());
  for (auto part : parts)
    blake3_hasher_update(&state, part.data(), part.size());
  Hash result;
  blake3_hasher_finalize(&state, result.data(), result.size());
  return result;
}

Hash digest(std::string_view data) { return hash_parts(data, {}); }

Bytes Reader::take(size_t n)
{
  require(n <= bytes.size(), "truncated BSG1 record");
  auto result = bytes.first(n);
  bytes = bytes.subspan(n);
  return result;
}

template <class T> static T read(Reader &reader)
{
  T value;
  std::memcpy(&value, reader.take(sizeof(T)).data(), sizeof(T));
  return value;
}

uint8_t Reader::u8() { return read<uint8_t>(*this); }
uint16_t Reader::u16() { return read<uint16_t>(*this); }
uint32_t Reader::u32() { return read<uint32_t>(*this); }
uint64_t Reader::u64() { return read<uint64_t>(*this); }
Id Reader::id() { return read<Id>(*this); }
Hash Reader::hash() { return read<Hash>(*this); }
void Reader::end() const { require(bytes.empty(), "trailing BSG1 data"); }

float Reader::f32()
{
  const auto bits = u32();
  require(bits != 0x80000000 && (bits & 0x7f800000) != 0x7f800000, "noncanonical BSG1 float");
  return std::bit_cast<float>(bits);
}

Matrix Reader::matrix()
{
  Matrix m;
  for (auto &v : m)
    v = f32();
  const float det = m[0] * (m[5] * m[10] - m[6] * m[9]) - m[1] * (m[4] * m[10] - m[6] * m[8]) +
                    m[2] * (m[4] * m[9] - m[5] * m[8]);
  require(std::isfinite(det), "singular transform");
  return m;
}

std::string Reader::text()
{
  const auto raw = take(u32());
  Reader r{raw};
  while (!r.bytes.empty()) {
    const auto first = r.u8();
    require(first && first < 0xf5 && (first < 128 || first >= 0xc2), "invalid UTF-8");
    if (first < 128)
      continue;
    const int n = first < 0xe0 ? 1 : first < 0xf0 ? 2 : 3;
    unsigned value = first & (0x3f >> n);
    for (int i = 0; i < n; ++i) {
      const auto next = r.u8();
      require((next & 0xc0) == 0x80, "invalid UTF-8 continuation");
      value = (value << 6) | (next & 0x3f);
    }
    require((n == 1 || value >= (n == 2 ? 0x800u : 0x10000u)) &&
                (value < 0xd800 || value > 0xdfff) && value <= 0x10ffff,
            "invalid UTF-8 scalar");
  }
  return {reinterpret_cast<const char *>(raw.data()), raw.size()};
}

MappedArena::~MappedArena()
{
#ifdef _WIN32
  if (data_ && copy_.empty())
    UnmapViewOfFile(data_);
#else
  if (data_)
    munmap(const_cast<uint8_t *>(data_), size_);
#endif
}

MappedArena MappedArena::open(const std::string &path)
{
  MappedArena arena;
#ifdef _WIN32
  struct Handle {
    HANDLE value;
    ~Handle()
    {
      if (value && value != INVALID_HANDLE_VALUE)
        CloseHandle(value);
    }
  };
  const Handle file{CreateFileW(std::filesystem::path(path).wstring().c_str(), GENERIC_READ,
                                FILE_SHARE_READ | FILE_SHARE_DELETE, nullptr, OPEN_EXISTING,
                                FILE_ATTRIBUTE_NORMAL, nullptr)};
  require(file.value != INVALID_HANDLE_VALUE, "cannot open input");
  LARGE_INTEGER size{};
  require(GetFileSizeEx(file.value, &size) && size.QuadPart >= 0 &&
              uint64_t(size.QuadPart) <= std::numeric_limits<size_t>::max(),
          "invalid input size");
  if (!size.QuadPart)
    return arena;
  const Handle mapping{CreateFileMappingW(file.value, nullptr, PAGE_READONLY, 0, 0, nullptr)};
  require(mapping.value != nullptr, "cannot map input");
  const void *view = MapViewOfFile(mapping.value, FILE_MAP_READ, 0, 0, 0);
  require(view != nullptr, "cannot map input");
  arena.data_ = static_cast<const uint8_t *>(view);
  arena.size_ = size_t(size.QuadPart);
#else
  int fd = -1;
  if (path.starts_with("fd:")) {
    auto end = path.data() + path.size();
    auto parsed = std::from_chars(path.data() + 3, end, fd);
    require(parsed.ec == std::errc{} && parsed.ptr == end && fd >= 0, "invalid file descriptor");
    fd = dup(fd);
  } else {
    fd = ::open(path.c_str(), O_RDONLY | O_CLOEXEC | O_NONBLOCK);
  }
  require(fd >= 0, "cannot open input");
  struct Close {
    int fd;
    ~Close() { close(fd); }
  } guard{fd};
  struct stat st{};
  require(!fstat(fd, &st) && S_ISREG(st.st_mode) && st.st_size >= 0 &&
              uint64_t(st.st_size) <= std::numeric_limits<size_t>::max(),
          "invalid input file size or type");
  if (!st.st_size)
    return arena;
  void *view = mmap(nullptr, size_t(st.st_size), PROT_READ, MAP_PRIVATE, fd, 0);
  require(view != MAP_FAILED, "cannot map input");
  arena.data_ = static_cast<const uint8_t *>(view);
  arena.size_ = size_t(st.st_size);
#endif
  return arena;
}

MappedArena MappedArena::retain(const std::string &path)
{
#ifdef _WIN32
  const auto mapped = open(path);
  MappedArena arena;
  if (mapped.size_) {
    arena.copy_.assign(mapped.data_, mapped.data_ + mapped.size_);
    arena.data_ = arena.copy_.data();
    arena.size_ = arena.copy_.size();
  }
  return arena;
#else
  return open(path);
#endif
}

void MappedArena::release_pages() const noexcept
{
#ifndef _WIN32
  // The mapping is read-only and backed by a file, so no private data is lost.
  if (data_)
    (void)madvise(const_cast<uint8_t *>(data_), size_, MADV_DONTNEED);
#endif
}

void Store::release_resident_pages(const ResidentCache &resident) noexcept
{
  std::set<const MappedArena *> seen;
  for (const auto &[_, slab] : resident) {
    if (slab.owner && seen.insert(slab.owner.get()).second)
      slab.owner->release_pages();
  }
}

void Store::compact_resident(ResidentCache &resident, const std::string &scratch_dir)
{
  // Live bytes as the transport lays them out, so padding never counts as dead.
  std::map<const MappedArena *, size_t> live;
  for (const auto &[_, slab] : resident) {
    if (slab.owner)
      live[slab.owner.get()] += slab.size ? (slab.size + 63) & ~size_t(63) : 64;
  }
  // Copying only when the dead bytes outnumber the live ones keeps the total copy
  // cost below the total freed, however often a large scene is edited.
  std::set<const MappedArena *> stale;
  for (const auto &[owner, bytes] : live) {
    if (owner->size() > 4096 && bytes < owner->size() / 2)
      stale.insert(owner);
  }
  if (stale.empty())
    return;
  static uint64_t seq = 0;
  const auto file =
      std::filesystem::path(scratch_dir) / ("resident-" + std::to_string(++seq) + ".bin");
  std::error_code ec;
  std::vector<std::pair<ResidentSlab *, size_t>> moved;
  {
    std::ofstream out(file, std::ios::binary | std::ios::trunc);
    size_t cursor = 0;
    for (auto &[_, slab] : resident) {
      if (!slab.owner || !stale.contains(slab.owner.get()))
        continue;
      moved.emplace_back(&slab, cursor);
      if (!slab.size)
        continue;
      static constexpr char zeros[64]{};
      const size_t padding = (64 - slab.size % 64) % 64;
      out.write(reinterpret_cast<const char *>(slab.owner->data() + slab.offset), slab.size);
      out.write(zeros, padding);
      cursor += slab.size + padding;
    }
    out.close();
    // Compaction only reclaims space: without room for the copy, keep the old arenas.
    if (!out) {
      std::filesystem::remove(file, ec);
      return;
    }
  }
  const auto compacted = std::make_shared<const MappedArena>(MappedArena::retain(file.string()));
  std::filesystem::remove(file, ec);
  for (auto [slab, offset] : moved) {
    slab->offset = offset;
    slab->owner = compacted;
  }
}

// The file transport is one immutable, tightly packed arena in descriptor order.
// Alignment bytes belong to the transport only and never enter a slab digest.
Store::Store(Bytes descriptor, Bytes arena)
{
  init(descriptor, arena, nullptr, nullptr, false);
}

Store::Store(Bytes descriptor, std::shared_ptr<const MappedArena> arena_owner,
             ResidentCache *resident, bool delta_arena)
{
  Bytes arena = arena_owner ? arena_owner->bytes() : Bytes{};
  init(descriptor, arena, std::move(arena_owner), resident, delta_arena);
}

void Store::init(Bytes descriptor, Bytes arena, std::shared_ptr<const MappedArena> arena_owner,
                 ResidentCache *resident, bool delta_arena)
{
  Reader r{descriptor}, data{arena};
  require(r.u32() == 0x31475342 && r.u16() == 1 && r.u16() == 0, "expected BSG1 v1.0");
  required = r.u64();
  require(required == 0, "unsupported BSG1 required feature");
  revision = r.u64();
  const auto count = r.u32();
  require(count && r.u32() == 64 &&
              descriptor.size() == 128 + uint64_t(count) * 64,
          "invalid descriptor length");
  root = r.hash();
  const auto schema = r.hash();
  const auto registry = registry_hash();
  // The compact v1 producer fingerprints its layout + reduced socket vocabulary.
  // Require the corresponding graph fingerprint as well; never infer a dialect
  // from a socket that failed to resolve.
  extended_registry = hex(schema) == "df595a9c6e2e5a916b3ff2734a22f5f85b5579f82b474afbbfa0a93d94b587c8" ||
      hex(schema) == "13505b81a9dacc0fb6c5aa8ba2f2480b111f99ff02afe3b054bc61d61ee837a8" ||
      hex(schema) == "6e9887d3e7bf01514940c55d1ed7b753f9bb5712c0ae7d9b94b9d3810f93141d";
  compact_registry = extended_registry ||
      hex(schema) == "ad6a2330d40d50ae7cc03d1aed12ea804522791d3bf0f8983d04660e2a270e1f";
  require(compact_registry || schema == hash_parts("BSG1/3B/1", {registry}),
          "BSG1 schema mismatch");
  require(r.hash() == hash_parts("BSG1/table", {descriptor.first(96), descriptor.subspan(128)}),
          "BSG1 table digest mismatch");
  // Only queue large streams. Small metadata records are cheaper to hash
  // while the descriptor is hot. Both inputs stay immutable until the join.
  struct Pending {
    Hash hash;
    Bytes identity, payload;
  };
  std::vector<Pending> pending;
  ResidentCache next_resident;
  const uint8_t *arena_base = arena.data();
  Hash previous{};
  for (uint32_t i = 0; i < count; ++i) {
    const auto h = r.hash();
    require(h > previous, "duplicate or unsorted slab");
    previous = h;
    const auto identity = r.bytes.first(24);
    Entry e{};
    e.kind = r.u16();
    e.format = r.u16();
    e.stride = r.u32();
    e.count = r.u64();
    const auto size = r.u64();
    require(!r.u64() && e.stride && size % e.stride == 0 && size / e.stride == e.count,
            "invalid slab extent");
    if (delta_arena && resident) {
      if (auto it = resident->find(h); it != resident->end()) {
        const auto &cached = it->second;
        require(cached.kind == e.kind && cached.format == e.format &&
                    cached.stride == e.stride && cached.count == e.count &&
                    cached.size == size && cached.owner &&
                    cached.offset <= cached.owner->size() &&
                    cached.size <= cached.owner->size() - cached.offset,
                "resident slab metadata mismatch");
        // An empty arena has no address to offset.
        if (cached.size)
          e.payload = Bytes{cached.owner->data() + cached.offset, cached.size};
        next_resident.emplace(h, cached);
        entries.emplace(h, e);
        continue;
      }
    }
    require(size <= data.bytes.size(), "invalid slab extent");
    e.payload = data.take(size);
    // CPU lease allocations are rounded independently, including empty slabs.
    // Also accept a tightly trimmed final allocation in a file transport.
    size_t padding = size ? (64 - size % 64) % 64 : 64;
    if (!data.bytes.empty()) {
      require(padding <= data.bytes.size(), "truncated slab padding");
      for (auto byte : data.take(padding))
        require(!byte, "nonzero alignment padding");
    }
    if (size >= (1u << 20))
      pending.push_back({h, identity, e.payload});
    else
      require(hash_parts("BSG1/slab", {schema, identity, e.payload}) == h,
              "BSG1 slab digest mismatch");
    if (resident && arena_owner) {
      const size_t offset = size ? static_cast<size_t>(e.payload.data() - arena_base) : 0;
      next_resident.emplace(
          h, ResidentSlab{e.kind, e.format, e.stride, e.count, offset, size_t(size), arena_owner});
    }
    entries.emplace(h, e);
  }
  data.end();
  auto verify = [&](size_t i) {
    const auto &p = pending[i];
    require(hash_parts("BSG1/slab", {schema, p.identity, p.payload}) == p.hash,
            "BSG1 slab digest mismatch");
  };
  if (pending.size() > 1 && !std::getenv("BA_CYCLES_SERIAL"))
    tbb::parallel_for(size_t(0), pending.size(), verify);
  else
    for (size_t i = 0; i < pending.size(); ++i)
      verify(i);
  if (resident && arena_owner)
    *resident = std::move(next_resident);
}

Reader Store::get(const Hash &h, uint16_t kind, uint16_t format, uint32_t stride)
{
  auto it = entries.find(h);
  require(it != entries.end(), "missing slab");
  auto &e = it->second;
  require(e.kind == kind && e.format == format && e.stride == stride, "incompatible slab layout");
  visited.push_back(h);
  e.used = true;
  return {e.payload};
}

Reader Store::stream(const Hash &h, uint16_t format, size_t count)
{
  static constexpr uint32_t strides[]{0, 1, 2, 4, 4, 4, 8, 12, 16, 12, 48};
  require(format && format < std::size(strides), "invalid stream format");
  auto r = get(h, 13, format, strides[format]);
  require(r.bytes.size() / strides[format] == count, "stream count mismatch");
  return r;
}

void Store::finish() const
{
  for (const auto &[_, entry] : entries)
    require(entry.used, "unreachable BSG1 slab");
}
} // namespace ba
