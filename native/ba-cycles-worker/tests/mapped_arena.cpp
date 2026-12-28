// A release build must keep the assertions.
#undef NDEBUG

#include "../bsg_reader.h"

#include <cassert>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <memory>
#include <stdexcept>
#include <vector>

#ifndef _WIN32
#  include <fcntl.h>
#  include <sys/stat.h>
#  include <unistd.h>
#endif

// Only a descriptor of the full registry dialect compares this; the fixtures
// below declare the compact one.
namespace ba
{
Hash registry_hash()
{
  return {};
}
}

namespace fs = std::filesystem;
using namespace ba;

static std::vector<uint8_t> pattern(size_t size, unsigned seed)
{
  std::vector<uint8_t> data(size);
  for (size_t i = 0; i < size; ++i)
    data[i] = uint8_t(i * 131u + seed);
  return data;
}

static void write_file(const fs::path &path, const std::vector<uint8_t> &data)
{
  std::ofstream out(path, std::ios::binary | std::ios::trunc);
  out.write(reinterpret_cast<const char *>(data.data()), data.size());
  out.close();
  assert(out);
}

static void append(std::vector<uint8_t> &out, const void *data, size_t size)
{
  const auto *bytes = static_cast<const uint8_t *>(data);
  out.insert(out.end(), bytes, bytes + size);
}

template<class T> static void put(std::vector<uint8_t> &out, T value)
{
  append(out, &value, sizeof(value));
}

static Hash hash_of(const std::vector<uint8_t> &data)
{
  return digest({reinterpret_cast<const char *>(data.data()), data.size()});
}

struct Fixture {
  std::vector<uint8_t> descriptor, arena;
  std::vector<Hash> hashes; // In the order of the payloads given.
};

// A BSG1 descriptor of raw byte streams, and the arena holding the payloads
// `send` marks. The others have to come from the resident cache.
static Fixture fixture(const std::vector<std::vector<uint8_t>> &payloads,
                       const std::vector<bool> &send)
{
  constexpr std::string_view schema_hex =
      "ad6a2330d40d50ae7cc03d1aed12ea804522791d3bf0f8983d04660e2a270e1f";
  Hash schema{};
  const auto nibble = [](char c) { return c <= '9' ? c - '0' : c - 'a' + 10; };
  for (size_t i = 0; i < schema.size(); ++i)
    schema[i] = uint8_t(nibble(schema_hex[2 * i]) * 16 + nibble(schema_hex[2 * i + 1]));

  struct Slab {
    std::vector<uint8_t> identity;
    size_t index;
  };
  std::map<Hash, Slab> slabs;
  Fixture result;
  for (size_t i = 0; i < payloads.size(); ++i) {
    std::vector<uint8_t> identity;
    put<uint16_t>(identity, 13);
    put<uint16_t>(identity, 1);
    put<uint32_t>(identity, 1);
    put<uint64_t>(identity, payloads[i].size());
    put<uint64_t>(identity, payloads[i].size());
    std::vector<uint8_t> hashed;
    append(hashed, "BSG1/slab", 9);
    append(hashed, schema.data(), schema.size());
    append(hashed, identity.data(), identity.size());
    append(hashed, payloads[i].data(), payloads[i].size());
    const Hash hash = hash_of(hashed);
    result.hashes.push_back(hash);
    assert(slabs.emplace(hash, Slab{identity, i}).second);
  }
  auto &d = result.descriptor;
  put<uint32_t>(d, 0x31475342);
  put<uint16_t>(d, 1);
  put<uint16_t>(d, 0);
  put<uint64_t>(d, 0);
  put<uint64_t>(d, 1);
  put<uint32_t>(d, uint32_t(slabs.size()));
  put<uint32_t>(d, 64);
  d.resize(64); // Root: the reader only keeps it.
  append(d, schema.data(), schema.size());
  std::vector<uint8_t> table;
  for (const auto &[hash, slab] : slabs) {
    append(table, hash.data(), hash.size());
    append(table, slab.identity.data(), slab.identity.size());
    put<uint64_t>(table, 0);
    if (!send[slab.index])
      continue;
    const auto &payload = payloads[slab.index];
    append(result.arena, payload.data(), payload.size());
    const size_t padding = payload.empty() ? 64 : (64 - payload.size() % 64) % 64;
    result.arena.resize(result.arena.size() + padding);
  }
  std::vector<uint8_t> hashed;
  append(hashed, "BSG1/table", 10);
  append(hashed, d.data(), d.size());
  append(hashed, table.data(), table.size());
  const Hash digest_of_table = hash_of(hashed);
  append(d, digest_of_table.data(), digest_of_table.size());
  append(d, table.data(), table.size());
  return result;
}

// Run one request the way the progressive worker does: verify it against the
// resident cache, read every slab back, then compact and release.
static void request(const fs::path &dir, Store::ResidentCache &cache,
                    const std::vector<std::vector<uint8_t>> &payloads,
                    const std::vector<bool> &send, bool delta)
{
  const auto input = fixture(payloads, send);
  const auto path = dir / "scene.bin";
  write_file(path, input.arena);
  {
    auto owner = std::make_shared<const MappedArena>(MappedArena::retain(path.string()));
    // The host removes its staged input once the frame arrives.
    fs::remove(path);
    Store store(input.descriptor, std::move(owner), &cache, delta);
    for (size_t i = 0; i < payloads.size(); ++i) {
      const auto bytes = store.get(input.hashes[i], 13).bytes;
      assert(bytes.size() == payloads[i].size() &&
             std::equal(bytes.begin(), bytes.end(), payloads[i].begin()));
    }
    store.finish();
  }
  Store::compact_resident(cache, dir.string());
  Store::release_resident_pages(cache);
  assert(cache.size() == payloads.size());
  assert(fs::is_empty(dir));
}

static std::weak_ptr<const MappedArena> owner_of(const Store::ResidentCache &cache,
                                                 const std::vector<uint8_t> &payload)
{
  return cache.at(fixture({payload}, {false}).hashes[0]).owner;
}

static bool refuses(const fs::path &path)
{
  try {
    MappedArena::open(path.string());
  }
  catch (const std::runtime_error &) {
    return true;
  }
  return false;
}

int main()
{
  const fs::path dir = fs::temp_directory_path() / "ba-mapped-arena-test";
  fs::remove_all(dir);
  fs::create_directories(dir);
  const fs::path file = dir / "input.bin";

  // Empty input needs no mapping.
  write_file(file, {});
  {
    const auto empty = MappedArena::open(file.string());
    assert(empty.empty() && empty.bytes().empty());
    empty.release_pages();
  }

  // Sizes need not be aligned; released pages read back the same, also after the
  // file is gone.
  const auto big = pattern((4u << 20) + 13, 17);
  write_file(file, big);
  {
#ifndef _WIN32
    const int fd = ::open(file.c_str(), O_RDONLY | O_CLOEXEC);
    assert(fd >= 0);
    const auto inherited = MappedArena::open("fd:" + std::to_string(fd));
    ::close(fd);
    assert(inherited.size() == big.size() && !std::memcmp(inherited.data(), big.data(), big.size()));
#endif
    auto first = MappedArena::open(file.string());
    assert(first.size() == big.size() && !std::memcmp(first.data(), big.data(), big.size()));
    MappedArena moved = std::move(first);
    assert(first.empty() && moved.size() == big.size());
#ifndef _WIN32
    fs::remove(file);
#endif
    moved.release_pages();
    assert(!std::memcmp(moved.data(), big.data(), big.size()));
  }

  fs::remove(file);
  assert(refuses(file));
  assert(refuses(dir));
#ifndef _WIN32
  assert(!mkfifo(file.c_str(), 0600));
  assert(refuses(file));
  fs::remove(file);
#endif

  const auto large = pattern(3u << 20, 1), edited = pattern(3u << 20, 2);
  const auto medium = pattern(64u << 10, 3), small = pattern(100, 4), none = pattern(0, 0);

  // An edit that kills most of an arena moves the survivors out of it, and the
  // next delta request reads them from their new place.
  {
    Store::ResidentCache cache;
    request(dir, cache, {large, medium, small, none}, {true, true, true, true}, false);
    const auto first = owner_of(cache, medium);
    request(dir, cache, {edited, medium, small, none}, {true, false, false, false}, true);
    assert(first.expired());
    assert(owner_of(cache, medium).lock()->size() < (128u << 10));
    request(dir, cache, {edited, medium, small, none}, {false, false, false, false}, true);
  }

  // An arena that is mostly live stays where it is.
  {
    Store::ResidentCache cache;
    request(dir, cache, {large, medium}, {true, true}, false);
    const auto first = owner_of(cache, large);
    request(dir, cache, {large, small}, {false, true}, true);
    assert(!first.expired() && first.lock() == owner_of(cache, large).lock());
  }

  // Padding is not dead space: many tiny slabs are not copied again and again.
  {
    std::vector<std::vector<uint8_t>> tiny;
    for (unsigned i = 0; i < 200; ++i)
      tiny.push_back(pattern(8, i));
    Store::ResidentCache cache;
    request(dir, cache, tiny, std::vector<bool>(tiny.size(), true), false);
    const auto first = owner_of(cache, tiny[0]);
    request(dir, cache, tiny, std::vector<bool>(tiny.size(), false), true);
    assert(!first.expired() && first.lock() == owner_of(cache, tiny[0]).lock());
  }

  // Only an empty slab survives: the arena is dropped, and the slab still resolves.
  {
    Store::ResidentCache cache;
    request(dir, cache, {large, none}, {true, true}, false);
    const auto first = owner_of(cache, none);
    request(dir, cache, {edited, none}, {true, false}, true);
    assert(first.expired());
    request(dir, cache, {edited, none}, {false, false}, true);
  }

  // A full arena replaces whatever was resident.
  {
    Store::ResidentCache cache;
    request(dir, cache, {large, medium}, {true, true}, false);
    const auto first = owner_of(cache, medium);
    request(dir, cache, {medium, small}, {true, true}, false);
    assert(first.expired());
  }

  fs::remove_all(dir);
  std::cout << "mapped_arena: ok\n";
  return 0;
}
