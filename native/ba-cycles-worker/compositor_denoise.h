#pragma once

#include "snapshot.h"

#include <OpenImageDenoise/oidn.hpp>
#include <iostream>
#ifdef _WIN32
#  include <fcntl.h>
#  include <io.h>
#endif

namespace ba {

// A parent worker sends native-endian RGBA f32 planes. OIDN uses RGB;
// the original alpha is copied back without filtering.
inline int compositor_denoise()
{
#ifdef _WIN32
  _setmode(_fileno(stdin), _O_BINARY);
  _setmode(_fileno(stdout), _O_BINARY);
#endif
  std::array<uint32_t, 5> header;
  require(bool(std::cin.read(reinterpret_cast<char *>(header.data()), sizeof(header))),
          "invalid compositor denoise header");
  const auto [width, height, flags, prefilter, quality] = header;
  require(width && height && uint64_t(width) * height <= INT32_MAX / 4 && flags <= 7 &&
              prefilter <= 2 && quality >= 1 && quality <= 3 && (!(flags & 4) || (flags & 2)),
          "invalid compositor denoise input");
  using Pixel = std::array<float, 4>;
  const size_t count = size_t(width) * height;
  const auto read_plane = [&]() {
    std::vector<Pixel> plane(count);
    require(bool(std::cin.read(reinterpret_cast<char *>(plane.data()), count * sizeof(Pixel))),
            "short compositor denoise plane");
    return plane;
  };
  auto color = read_plane();
  auto albedo = flags & 2 ? read_plane() : std::vector<Pixel>{};
  auto normal = flags & 4 ? read_plane() : std::vector<Pixel>{};
  auto device = oidn::newDevice(oidn::DeviceType::CPU);
  const auto check = [&] {
    const char *error = nullptr;
    if (device.getError(error) != oidn::Error::None)
      throw std::runtime_error(error ? error : "Open Image Denoise failed");
  };
  check();
  device.commit();
  check();
  const auto set_image = [&](oidn::FilterRef &filter, const char *name, std::vector<Pixel> &plane) {
    filter.setImage(name, plane.data(), oidn::Format::Float3, width, height, 0, sizeof(Pixel));
  };
  const auto new_filter = [&] {
    auto filter = device.newFilter("RT");
    filter.set("quality", quality == 2 ? oidn::Quality::Balanced :
#if OIDN_VERSION >= 20300
                                                   quality == 3 ? oidn::Quality::Fast :
#endif
                                                                  oidn::Quality::High);
    return filter;
  };
  const auto execute = [&](oidn::FilterRef &filter) {
    filter.commit();
    check();
    filter.execute();
    check();
  };
  std::vector<Pixel> output(count);
  if (prefilter == 2) {
    const auto clean = [&](const char *name, std::vector<Pixel> &plane) {
      if (plane.empty())
        return;
      auto filter = new_filter();
      set_image(filter, name, plane);
      set_image(filter, "output", output);
      execute(filter);
      plane.swap(output);
    };
    clean("albedo", albedo);
    clean("normal", normal);
  }
  auto filter = new_filter();
  set_image(filter, "color", color);
  set_image(filter, "output", output);
  if (!albedo.empty())
    set_image(filter, "albedo", albedo);
  if (!normal.empty())
    set_image(filter, "normal", normal);
  filter.set("hdr", bool(flags & 1));
  filter.set("cleanAux", prefilter != 0);
  execute(filter);
  for (size_t i = 0; i < count; ++i)
    output[i][3] = color[i][3];
  std::cout.write(reinterpret_cast<const char *>(output.data()), count * sizeof(Pixel));
  require(bool(std::cout), "could not write denoised compositor pixels");
  return 0;
}

}  // namespace ba
