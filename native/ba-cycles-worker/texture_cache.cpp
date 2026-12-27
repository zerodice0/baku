#include "texture_cache.h"

#include "util/image_maketx.h"

#include <json.hpp>

#include <filesystem>
#include <fstream>
#include <iostream>
#include <stdexcept>

namespace ba {
int generate_texture_cache(const char *manifest)
{
  using namespace ccl;
  std::ifstream file(std::filesystem::u8path(manifest), std::ios::binary);
  if (!file) {
    throw std::runtime_error("Could not read texture cache manifest");
  }
  const auto jobs = nlohmann::json::parse(file);
  auto results = nlohmann::json::array();
  for (const auto &job : jobs) {
    const auto alpha = job.at(3).get<std::string>();
    const auto mode = alpha == "unassociated" ? IMAGE_ALPHA_UNASSOCIATED :
                      alpha == "associated" ? IMAGE_ALPHA_ASSOCIATED :
                      alpha == "channel_packed" ? IMAGE_ALPHA_CHANNEL_PACKED :
                      alpha == "ignore" ? IMAGE_ALPHA_IGNORE : IMAGE_ALPHA_AUTO;
    results.push_back(make_tx(job.at(0).get<std::string>(), job.at(1).get<std::string>(),
                              ustring(job.at(2).get<std::string>()), mode, IMAGE_FORMAT_PLAIN));
  }
  std::cout << results.dump() << '\n';
  return 0;
}
}  // namespace ba
