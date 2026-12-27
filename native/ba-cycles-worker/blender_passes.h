#pragma once

#include "snapshot.h"
#include "scene/background.h"
#include "scene/film.h"
#include "scene/object.h"
#include "scene/pass.h"
#include "scene/shader.h"
#include "session/output_driver.h"
#include <json.hpp>

namespace ba {
// The legacy --aovs plate output has different alpha/depth semantics.
// Blender pass requests use native Cycles buffers without plate postprocessing.
class BlenderPasses final : public ccl::OutputDriver {
 public:
  BlenderPasses(const std::string &path, Sync &sync, ccl::Scene &scene, int width, int height)
      : width_(width), height_(height)
  {
    using namespace ccl;
    using Json = nlohmann::json;
    require(fs::file_size(path) <= (32u << 20), "Blender pass request exceeds protocol limit");
    std::ifstream input(path);
    const auto job = Json::parse(input);
    require(job.at("version") == 1, "unsupported Blender pass protocol version");
    const float alpha = job.at("alpha_threshold").get<float>();
    require(std::isfinite(alpha) && alpha >= 0 && alpha <= 1, "invalid pass alpha threshold");
    scene.film->set_pass_alpha_threshold(alpha);
    if (const auto &mist = job.at("mist"); !mist.is_null()) {
      scene.film->set_mist_start(mist.at(0).get<float>());
      scene.film->set_mist_depth(mist.at(1).get<float>());
      const int mode = mist.at(2).get<int>();
      scene.film->set_mist_falloff(mode == 0 ? 2.0f : mode == 2 ? 0.5f : 1.0f);
    }
    const auto &objects = job.at("objects");
    auto configure_actors = [&](auto &actors) {
      for (auto &[_, actor] : actors) {
        const auto it = objects.find(actor.pose.name);
        if (it != objects.end()) {
          actor.node->set_pass_id(it->at(0).template get<int>());
          actor.node->set_lightgroup(ustring(it->at(1).template get<std::string>()));
          if (it->size() > 2)
            actor.node->set_asset_name(ustring(it->at(2).template get<std::string>()));
        }
      }
    };
    configure_actors(sync.objects);
    configure_actors(sync.lights);
    const ustring world_group(job.at("world_lightgroup").get<std::string>());
    scene.background->set_lightgroup(world_group);
    if (sync.background)
      sync.background->set_lightgroup(world_group);
    const auto &materials = job.at("materials");
    for (auto &[id, graph] : sync.graphs) {
      const auto it = materials.find(hex(id));
      if (it != materials.end() && graph.material.shader) {
        const auto &meta = *it;
        graph.material.shader->set_pass_id(meta.is_array() ? meta.at(0).get<int>() : meta.get<int>());
        if (meta.is_array())
          graph.material.shader->name = ustring(meta.at(1).get<std::string>());
      }
    }
    const auto &requests = job.at("passes");
    require(requests.is_array() && !requests.empty() && requests.size() <= 128 &&
                requests.at(0).at("kind") == "combined", "invalid Blender pass list");
    const auto count = size_t(width) * size_t(height);
    size_t total_components = 0;
    bool catcher = false;
    CryptomatteType crypto = CRYPT_NONE;
    int crypto_depth = 0;
    std::set<std::string> names;
    for (const auto &request : requests) {
      const auto &kind = request.at("kind");
      if (kind == "combined" || kind == "aov_color" || kind == "aov_value")
        require(names.insert(request.at("name").get<std::string>()).second,
                "duplicate Cycles pass name");
    }
    for (const auto &request : requests) {
      static const std::map<std::string, PassType> types{
          {"combined", PASS_COMBINED}, {"depth", PASS_DEPTH}, {"mist", PASS_MIST},
          {"position", PASS_POSITION}, {"normal", PASS_NORMAL}, {"vector", PASS_MOTION},
          {"uv", PASS_UV}, {"object_index", PASS_OBJECT_ID}, {"material_index", PASS_MATERIAL_ID},
          {"diffuse_direct", PASS_DIFFUSE_DIRECT}, {"diffuse_indirect", PASS_DIFFUSE_INDIRECT},
          {"diffuse_color", PASS_DIFFUSE_COLOR}, {"glossy_direct", PASS_GLOSSY_DIRECT},
          {"glossy_indirect", PASS_GLOSSY_INDIRECT}, {"glossy_color", PASS_GLOSSY_COLOR},
          {"transmission_direct", PASS_TRANSMISSION_DIRECT},
          {"transmission_indirect", PASS_TRANSMISSION_INDIRECT},
          {"transmission_color", PASS_TRANSMISSION_COLOR}, {"emission", PASS_EMISSION},
          {"environment", PASS_BACKGROUND}, {"ao", PASS_AO}, {"shadow_catcher", PASS_SHADOW_CATCHER},
          {"volume_direct", PASS_VOLUME_DIRECT}, {"volume_indirect", PASS_VOLUME_INDIRECT},
          {"volume_scatter", PASS_VOLUME_SCATTER}, {"volume_transmit", PASS_VOLUME_TRANSMIT},
          {"volume_majorant", PASS_VOLUME_MAJORANT}, {"noisy_image", PASS_COMBINED},
          {"noisy_shadow", PASS_SHADOW_CATCHER}, {"denoising_albedo", PASS_DENOISING_ALBEDO},
          {"denoising_specular_albedo", PASS_DENOISING_SPECULAR_ALBEDO},
          {"denoising_normal", PASS_DENOISING_NORMAL}, {"denoising_roughness", PASS_DENOISING_ROUGHNESS},
          {"denoising_depth", PASS_DENOISING_DEPTH}, {"denoising_backward_motion", PASS_DENOISING_BACKWARD_MOTION},
          {"denoising_specular_motion", PASS_DENOISING_SPECULAR_MOTION},
          {"debug_sample_count", PASS_SAMPLE_COUNT}, {"render_time", PASS_RENDER_TIME},
          {"aov_color", PASS_AOV_COLOR}, {"aov_value", PASS_AOV_VALUE}, {"lightgroup", PASS_COMBINED},
          {"crypto_object", PASS_CRYPTOMATTE}, {"crypto_material", PASS_CRYPTOMATTE},
          {"crypto_asset", PASS_CRYPTOMATTE},
      };
      const auto kind = request.at("kind").get<std::string>();
      const auto found = types.find(kind);
      if (found == types.end())
        throw std::runtime_error("unsupported Blender pass: " + kind);
      const auto type = found->second;
      const auto channels = request.at("channels").get<std::string>();
      const auto name = request.at("name").get<std::string>();
      const std::string key = "p" + std::to_string(planes_.size());
      require(!name.empty() && name.find('\0') == std::string::npos, "invalid Blender pass name");
      const bool custom = type == PASS_AOV_COLOR || type == PASS_AOV_VALUE;
      auto cy_name = name;
      if (type == PASS_CRYPTOMATTE) {
        require(name.size() >= 2 && name[name.size() - 2] == '0' &&
                    name.back() >= '0' && name.back() <= '7',
                "invalid Cryptomatte pass rank");
        const auto type_flag = kind == "crypto_object" ? CRYPT_OBJECT :
            kind == "crypto_material" ? CRYPT_MATERIAL : CRYPT_ASSET;
        crypto = CryptomatteType(crypto | type_flag);
        crypto_depth = std::max(crypto_depth, int(name.back() - '0') + 1);
        require(names.insert(cy_name).second, "duplicate Cryptomatte pass name");
      } else if (!custom && kind != "combined") {
        cy_name = key;
        while (!names.insert(cy_name).second)
          cy_name += '_';
      }
      auto *pass = scene.create_node<Pass>();
      pass->set_type(type);
      pass->set_name(ustring(cy_name));
      if (kind.starts_with("denoising_") || kind.starts_with("noisy_") || kind == "lightgroup")
        pass->set_mode(PassMode::NOISY);
      if (kind == "lightgroup")
        pass->set_lightgroup(ustring(name));
      int components = pass->get_info().num_components;
      // Cycles keeps volume scatter and transmit as one RGBE float and expands it
      // to RGB when the pass is read.
      if (components == 1 && (type == PASS_VOLUME_SCATTER || type == PASS_VOLUME_TRANSMIT))
        components = 3;
      require(components > 0 && size_t(components) == channels.size(), "invalid Blender pass channel count");
      total_components += components;
      require(count <= ((size_t(2) << 30) / sizeof(float)) / total_components,
              "Blender pass buffers exceed 2 GiB");
      planes_.push_back({type, cy_name, key, channels, std::vector<float>(count * components)});
      catcher |= type == PASS_SHADOW_CATCHER;
      if (type == PASS_MOTION)
        scene.integrator->set_motion_blur(false);
    }
    scene.film->set_use_approximate_shadow_catcher(!catcher);
    scene.film->set_cryptomatte_passes(crypto);
    scene.film->set_cryptomatte_depth(crypto_depth);
  }

  void write_render_tile(const Tile &tile) override
  {
    complete_ = false;
    if (tile.size != tile.full_size || tile.size.x != width_ || tile.size.y != height_) {
      error_ = "incomplete Blender pass tile";
      return;
    }
    for (auto &plane : planes_) {
      if (!tile.get_pass_pixels(plane.name, int(plane.channels.size()), plane.pixels.data())) {
        error_ = "Cycles did not deliver Blender pass: " + plane.name;
        return;
      }
      if (plane.type == ccl::PASS_DEPTH) {
        for (float &depth : plane.pixels) {
          if (!(depth > 0.0f) || !std::isfinite(depth))
            depth = 1.0e10f;
        }
      }
    }
    complete_ = true;
  }

  void write(const std::string &path) const
  {
    if (!complete_)
      throw std::runtime_error(error_.empty() ? "incomplete Blender pass render" : error_);
    std::vector<std::string> names;
    std::vector<NamedExrChannel> channels;
    for (const auto &plane : planes_) {
      for (int i = 0; i < int(plane.channels.size()); ++i) {
        names.push_back(plane.key + "." + plane.channels[size_t(i)]);
        channels.push_back({plane.pixels.data(), int(plane.channels.size()), i});
      }
    }
    write_named_exr(width_, height_, path, names, channels);
  }

 private:
  struct Plane {
    ccl::PassType type;
    std::string name, key, channels;
    std::vector<float> pixels;
  };
  int width_, height_;
  bool complete_ = false;
  std::string error_;
  std::vector<Plane> planes_;
};
} // namespace ba
