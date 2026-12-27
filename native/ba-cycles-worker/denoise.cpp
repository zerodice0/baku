#include "denoise.h"

#include "session/denoising.h"
#include "util/log.h"
#include "util/path.h"

#include <OpenImageIO/sysutil.h>
#include <json.hpp>

#include <algorithm>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <stdexcept>

namespace ba {
int denoise_animation(const char *manifest)
{
  using namespace ccl;
  std::ifstream file(std::filesystem::u8path(manifest), std::ios::binary);
  if (!file) {
    throw std::runtime_error("Could not read denoising manifest");
  }
  const auto request = nlohmann::json::parse(file);
  if (request.at("frames").empty()) {
    throw std::runtime_error("No input file paths specified.");
  }

  log_init(nullptr);
  const auto worker_dir = std::filesystem::path(OIIO::Sysutil::this_program_path()).parent_path();
  path_init(worker_dir.string(), std::filesystem::u8path(manifest).parent_path().string());
  DenoiseParams params;
  params.use = true;
  params.type = request.at("denoiser") == "OPTIX" ? DENOISER_OPTIX : DENOISER_OPENIMAGEDENOISE;
  params.use_gpu = request.at("use_gpu").get<bool>();
  const auto usable = [](const DeviceInfo &info) {
    return info.error_msg.empty() && info.meets_driver_requirement;
  };
  const uint gpu_mask = params.type == DENOISER_OPTIX ? DEVICE_MASK(DEVICE_OPTIX) : DEVICE_MASK_ALL;
  auto devices = Device::available_devices(params.use_gpu ? gpu_mask | DEVICE_MASK(DEVICE_CPU) :
                                                        DEVICE_MASK(DEVICE_CPU));
  auto device = std::find_if(devices.begin(), devices.end(), [&](const DeviceInfo &info) {
    return info.type != DEVICE_CPU && usable(info) && (info.denoisers & params.type);
  });
  if (device == devices.end()) {
    device = std::find_if(devices.begin(), devices.end(), [&](const DeviceInfo &info) {
      return info.type == DEVICE_CPU && usable(info);
    });
  }
  if (device == devices.end()) {
    std::cerr << "Failed to create denoiser\n";
    return 1;
  }
  const auto passes = request.at("passes").get<std::string>();
  params.passes = DENOISER_PASS_NONE;
  if (passes != "RGB") {
    params.passes |= DENOISER_PASS_ALBEDO;
  }
  if (passes == "RGB_ALBEDO_NORMAL") {
    params.passes |= DENOISER_PASS_NORMAL;
  }
  const auto quality = request.at("quality").get<std::string>();
  params.quality = quality == "FAST" ? DENOISER_QUALITY_FAST :
                   quality == "BALANCED" ? DENOISER_QUALITY_BALANCED : DENOISER_QUALITY_HIGH;
  const auto prefilter = request.at("prefilter").get<std::string>();
  params.prefilter = prefilter == "NONE" ? DENOISER_PREFILTER_NONE :
                     prefilter == "FAST" ? DENOISER_PREFILTER_FAST : DENOISER_PREFILTER_ACCURATE;

  DenoiserPipeline pipeline(*device, params);
  for (const auto &frame : request.at("frames")) {
    pipeline.input.push_back(frame.at(0).get<std::string>());
    pipeline.output.push_back(frame.at(1).get<std::string>());
  }
  if (!pipeline.run()) {
    std::cerr << pipeline.error << '\n';
    return 1;
  }
  return 0;
}
}  // namespace ba
