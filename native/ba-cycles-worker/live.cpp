#include "live.h"
#include "bake.h"
#include "external.h"
#include "cycles_limits.h"
#include <iostream>
#include "control.h"
#include "optix_sync.h"
#include "ranges.h"

#include "scene/integrator.h"
#include "scene/pass.h"
#include "scene/scene.h"
#include "session/output_driver.h"
#include "session/session.h"

#include <condition_variable>
#include <csignal>
#include <future>
#include <mutex>
#include <optional>
#include <thread>
#if defined(__GLIBC__)
#  include <malloc.h>
#endif

namespace ba
{
namespace
{
using namespace ccl;

// One pending descriptor; the input thread also owns cancellation. Never
// hold the publication lock across cancel(): it joins the output callback.
struct Mailbox {
  std::mutex publication, lifecycle;
  std::condition_variable ready;
  std::optional<Request> pending;
  uint64_t latest = 0;
  bool closed = false;
  bool synchronous = false;
  Session *running = nullptr; // lifecycle lock
  uint64_t running_id = 0;     // lifecycle lock

  bool current(uint64_t request_id)
  {
    std::lock_guard lock(publication);
    return request_id == latest;
  }
};

struct Stream final : OutputDriver {
  Session &session;
  Mailbox &mail;
  const bool oidn;
  Sync sync;
  Request request{};
  Settings settings{};
  Slot slots[2];
  uint64_t seq = 0;
  size_t index = 0;
  std::exception_ptr error;
  std::future<void> display_ready;
  std::string last_scene_path, last_arena_path;
  uint64_t last_revision = 0;
  bool last_had_lease = false;
  bool last_preview_optix = false;
  std::optional<bool> last_denoise;

  const int work_states;

  Stream(Session &session, Mailbox &mail, bool oidn)
      : session(session), mail(mail), oidn(oidn), work_states(gpu_work_states(*session.device))
  {
  }

  bool reusable(const Request &request) const
  {
    return sync.width && request.revision == last_revision &&
           request.scene == last_scene_path && request.arena == last_arena_path &&
           request.width == sync.width && request.height == sync.height &&
           request.lease.empty() && !last_had_lease;
  }

  void prepare(const fs::path &scratch, SessionParams &params, Store *store)
  {
    check_gpu_work(work_states, request.width, request.height, request.milestones.back());
    const bool first = !sync.width;
    auto &scene = *session.scene;
    const auto previous = settings.profile;
    if (store) {
      settings = populate(scene, *store, scratch, sync, request.width, request.height, false);
    } else {
      sync.changes = {};
    }
    settings.samples = request.milestones.back();
    settings.denoise = true;
    const bool effective_oidn = request.denoise.value_or(oidn);
    const bool preview_optix = !effective_oidn && request.milestones.size() > 1 &&
                               params.device.type == DEVICE_OPTIX &&
                               settings.profile.denoiser_type == 0;
    const bool reapply_profile = !first && (previous != settings.profile ||
                                            request.denoise != last_denoise ||
                                            preview_optix != last_preview_optix);
    if (first) {
      // Build the first display LUT while Cycles prepares kernels and BVHs.
      // Own the key independently of a cancelled/superseded request.
      display_ready = std::async([display = settings.display] { validate_display(display); });
      configure(scene, settings);
      // Keep both passes alive: denoising is for previews, the default
      // production output is the same noisy Combined pass as one-shot.
      auto *raw = scene.create_node<Pass>();
      raw->set_type(PASS_COMBINED);
      raw->set_mode(PassMode::NOISY);
      raw->set_name(ustring("Raw"));
    } else {
      scene.integrator->set_aa_samples(settings.samples);
      if (reapply_profile)
        apply_profile(scene, settings.profile);
    }
    if (preview_optix && (first || reapply_profile)) {
      scene.integrator->set_denoiser_type(DENOISER_OPTIX);
      scene.integrator->set_denoise_use_gpu(true);
    }
    scene.integrator->set_seed(settings.seed);
    // Final-only farm renders never publish denoised pixels. Avoid building
    // an OIDN/OptiX denoising pipeline when no milestone can consume it.
    const bool denoise =
        request.denoise_start && (effective_oidn || request.milestones.size() > 1);
    if (denoise)
      check_denoise(scene, settings.width, settings.height,
                    scene.integrator->get_denoise_use_gpu());
    // A job without denoising leaves its passes noisy for good. This one may want the
    // denoised picture, and would read it from a pass that holds none.
    for (Pass *pass : scene.passes)
      if (pass->get_name() == "Combined")
        pass->set_mode(PassMode::DENOISED);
    scene.integrator->set_use_denoise(denoise);
    scene.integrator->set_denoise_start_sample(request.denoise_start);
    params.samples = settings.samples;
    params.use_sample_subset = true;
    params.sample_subset_length = request.milestones.front();
    BufferParams buffer;
    buffer.width = buffer.full_width = settings.width;
    buffer.height = buffer.full_height = settings.height;
    index = 0;
    const auto &d = sync.changes;
    transform_only = request.lease.empty() && d.objects && !d.structural && !d.meshes &&
                     !d.shaders && !d.camera;
    blas_builds = 0;
    vertex_bytes = 0;
    tlas_builds = 0;
    tlas_refits = 0;
    last_scene_path = request.scene;
    last_arena_path = request.arena;
    last_revision = request.revision;
    last_had_lease = !request.lease.empty();
    last_preview_optix = preview_optix;
    last_denoise = request.denoise;
    session.progress.reset();
    trace_progress(session.progress);
    session.reset(params, buffer);
  }

  void write_render_tile(const Tile &tile) override
  {
    try {
      if (!mail.current(request.request_id) || session.progress.get_cancel())
        return;
      // Do not publish a proxy frame if the external BLAS or table splice
      // failed. The release line follows the joined render, not this tile.
      if (!request.lease.empty())
        ExternalLease::verify_upload();
      const auto spp = request.milestones.at(index);
      const bool denoised = request.denoise_start && spp >= request.denoise_start &&
                            (request.denoise.value_or(oidn) || spp != settings.samples);
      require(tile.size == tile.full_size && tile.size.x == settings.width &&
                  tile.size.y == settings.height,
              "incomplete progressive tile");
      const size_t count = size_t(settings.width) * settings.height;
      const auto before_read = Clock::now();
      // The next request supersedes this frame. Only milestones within
      // one request can still have readers when another frame is published.
      auto &slot = slots[request.milestones.size() == 1 ? 0 : seq % 2];
      auto *h = slot.prepare(count);
      auto *rgba = reinterpret_cast<unsigned char *>(h + 1);
      auto *linear = reinterpret_cast<float *>(rgba + count * 4);
      require(tile.get_pass_pixels(denoised ? "Combined" : "Raw", 4, linear),
              "incomplete progressive tile");
      const auto before_convert = Clock::now();
      if (display_ready.valid())
        display_ready.wait();
      convert_frame(linear, settings.width, settings.height, settings.display, rgba);
      if (phases_enabled()) {
        const auto ms = [](auto a, auto b) {
          return std::chrono::duration<double, std::milli>(b - a).count();
        };
        std::fprintf(stderr, "cycles-film %llu %.3f %.3f %.3f %.3f\n",
                     static_cast<unsigned long long>(request.request_id),
                     ms(request.received, before_read), ms(before_read, before_convert),
                     ms(before_convert, Clock::now()), phase_ms(before_read));
      }
      std::lock_guard lock(mail.publication);
      if (request.request_id != mail.latest)
        return;
      h->revision = request.revision;
      h->request_id = request.request_id;
      h->samples_done = spp;
      h->width = settings.width;
      h->height = settings.height;
      h->denoised = denoised;
      h->elapsed_ms =
          std::chrono::duration<double, std::milli>(Clock::now() - request.received).count();
      slot.commit(++seq);
      const auto &d = sync.changes;
      notify(*h, slot.path(), d.meshes, d.shaders, d.objects, d.camera);
      // Cycles 5.3 reads the subset again before scheduling its next work.
      // Grow only the prefix on the render thread: no reset, replay, or
      // change to the integrator's blue-noise sequence length.
      if (++index < request.milestones.size())
        session.params.sample_subset_length = request.milestones[index];
    } catch (...) {
      error = std::current_exception();
    }
  }
};

// A bake replaces the session's output driver, pass layout and integrator.
// Keep it isolated from the progressive session and serialize file-producing
// commands: a later input line must never silently drop a requested bake.
void bake_request(const Request &job, SessionParams params, const fs::path &scratch)
{
  auto descriptor = load(job.scene);
  auto arena = MappedArena::open(job.arena);
  std::optional<Store> store(std::in_place, descriptor, arena.bytes());
  require(job.revision == store->revision, "control/BSG1 revision mismatch");
  SceneParams scene_params;
  scene_params.use_texture_cache = false;
  scene_params.bvh_type = BVH_TYPE_STATIC;
  if (store->has_osl_asset()) {
#ifdef WITH_OSL
    scene_params.shadingsystem = SHADINGSYSTEM_OSL;
#else
    throw std::runtime_error("OSL ShaderNodeScript requires ba-cycles-worker built with WITH_CYCLES_OSL");
#endif
  }
  params.use_sample_subset = false;
  Session session(params, scene_params);
  require(!session.device->have_error(), "Cycles bake device initialization failed");
  Sync sync;
  auto settings = populate(*session.scene, *store, scratch, sync, job.width, job.height, false, false);
  // Cycles owns copies of everything now.
  store.reset();
  arena = {};
  descriptor.clear();
  descriptor.shrink_to_fit();
  configure(*session.scene, settings);
  auto *target = sync.target(job.bake_object).node;
  BakeOptions bake_opts;
  bake_opts.type = job.bake_type;
  bake_opts.pass_filter = job.bake_pass_filter;
  bake_opts.margin = job.margin;
  bake_opts.margin_type = job.bake_margin_type;
  bake_opts.material_slots = job.bake_material_slots;
  bake_opts.normal_space = job.bake_normal_space;
  bake_opts.normal_r = job.bake_normal_r;
  bake_opts.normal_g = job.bake_normal_g;
  bake_opts.normal_b = job.bake_normal_b;
  bake_opts.selected_to_active = !job.bake_sources.empty();
  for (const auto &src_id : job.bake_sources)
    bake_opts.sources.push_back(sync.target(src_id).node);
  bake_opts.use_cage = job.bake_use_cage;
  if (!job.bake_cage_object.empty())
    bake_opts.cage = sync.target(job.bake_cage_object).node;
  bake_opts.cage_extrusion = job.bake_cage_extrusion;
  bake_opts.max_ray_distance = job.bake_max_ray_distance;
  auto n = bake(session, params, target, settings, bake_opts, job.exr, job.png);
  std::cout << "{\"revision\":" << job.revision << ",\"request_id\":" << job.request_id
            << ",\"texels\":" << n << "}" << std::endl;
  require(bool(std::cout), "bake notification failed");
}

void render(std::unique_ptr<Session> &current, SessionParams params, SceneParams scene_params,
            Mailbox &mail, const fs::path &scratch, bool oidn)
{
  Store::ResidentCache resident_slabs;
  Stream *stream = nullptr;
  bool current_osl = false;
  for (;;) {
    Request request;
    {
      std::unique_lock lock(mail.publication);
      mail.ready.wait(lock, [&] { return mail.closed || mail.pending; });
      if (!mail.pending)
        return;
      request = std::move(*mail.pending);
      mail.pending.reset();
    }
    if (!request.bake_object.empty()) {
      bake_request(request, params, scratch);
      std::lock_guard lock(mail.publication);
      mail.synchronous = false;
      mail.ready.notify_all();
      continue;
    }
    std::vector<uint8_t> descriptor;
    std::optional<Store> store;
    if (!stream || !stream->reusable(request)) {
      descriptor = load(request.scene);
      auto arena = std::make_shared<const MappedArena>(MappedArena::retain(request.arena));
      store.emplace(descriptor, arena, &resident_slabs, request.delta_arena);
      require(request.revision == store->revision, "control/BSG1 revision mismatch");
      const bool osl = store->has_osl_asset();
      if (!stream || current_osl != osl) {
        if (osl) {
#ifdef WITH_OSL
          require(params.device.type == DEVICE_CPU || params.device.type == DEVICE_OPTIX,
                  "OSL ShaderNodeScript requires a CPU or OptiX device");
          scene_params.shadingsystem = SHADINGSYSTEM_OSL;
#else
          throw std::runtime_error("OSL ShaderNodeScript requires ba-cycles-worker built with WITH_CYCLES_OSL");
#endif
        } else {
          scene_params.shadingsystem = SHADINGSYSTEM_SVM;
        }
        const uint64_t seq = stream ? stream->seq : 0;
        current.reset();
        const auto session_start = Clock::now();
        current = std::make_unique<Session>(params, scene_params);
        require(!current->device->have_error(), "Cycles device initialization failed");
        if (phases_enabled())
          std::fprintf(stderr, "cycles-session %.3f %d %d\n",
                       std::chrono::duration<double, std::milli>(Clock::now() - session_start).count(),
                       TaskScheduler::max_concurrency(), params.use_auto_tile);
        auto driver = std::make_unique<Stream>(*current, mail, oidn);
        driver->seq = seq;
        stream = driver.get();
        current->set_output_driver(std::move(driver));
        current_osl = osl;
      }
    }
    auto &out = *stream;
    auto &session = *current;
    out.request = std::move(request);
    std::unique_ptr<ExternalLease> lease;
    out.prepare(scratch, params, store ? &*store : nullptr);
    if (store) {
      // The Store views the arenas, so it goes before they move or leave memory.
      store.reset();
      Store::compact_resident(resident_slabs, scratch.string());
      Store::release_resident_pages(resident_slabs);
#if defined(__GLIBC__)
      if (out.sync.changes.meshes || out.sync.changes.structural)
        (void)malloc_trim(0);
#endif
    }
    if (!out.request.lease.empty()) {
      auto &actor = out.sync.target(out.request.lease_object);
      auto &shape = out.sync.shapes.at(actor.mesh);
      lease = std::make_unique<ExternalLease>();
      lease->attach(session, static_cast<ccl::Mesh *>(shape.node), out.request.lease);
      // The next frame must restore canonical positions, even if it reuses
      // this exact snapshot without a lease.
      shape.hash = {};
      shape.layout = {};
    }
    {
      std::lock_guard lock(mail.lifecycle);
      if (!mail.current(out.request.request_id))
        continue;
      session.start();
      mail.running = &session;
      mail.running_id = out.request.request_id;
    }
    session.wait();
    {
      std::lock_guard lock(mail.lifecycle);
      mail.running = nullptr;
    }
#if defined(__GLIBC__)
    if (out.sync.changes.meshes || out.sync.changes.structural)
      (void)malloc_trim(0);
#endif
    if (out.error)
      std::rethrow_exception(out.error);
    if (session.progress.get_error())
      throw std::runtime_error(session.progress.get_error_message());
    require(!session.device->have_error(), "Cycles device error");
    require(!mail.current(out.request.request_id) ||
                out.index == out.request.milestones.size(),
            "incomplete progressive render");
    if (lease) {
      auto stats = lease->stats();
      lease.reset();
      std::lock_guard lock(mail.publication);
      std::cout << "{\"released\":" << out.request.revision << ",\"request_id\":"
                << out.request.request_id << ",\"stats\":" << stats << "}" << std::endl;
      require(bool(std::cout), "lease release notification failed");
      mail.synchronous = false;
      mail.ready.notify_all();
    }
  }
}
} // namespace

int serve(SessionParams params, SceneParams scene_params, const fs::path &scratch, bool oidn)
{
#ifndef _WIN32
  // A closed viewer must unwind the mapping owners, not strand files in
  // /dev/shm via the default SIGPIPE termination.
  require(std::signal(SIGPIPE, SIG_IGN) != SIG_ERR, "setting SIGPIPE handler failed");
#endif
  Mailbox mail;
  std::unique_ptr<Session> session;
  std::exception_ptr failed;
  std::thread controller([&] {
    try {
      render(session, params, scene_params, mail, scratch, oidn);
    } catch (const std::exception &e) {
      std::lock_guard lock(mail.publication);
      failed = std::current_exception();
      failure(e.what());
      mail.ready.notify_all();
    }
  });
  std::exception_ptr input_error;
  try {
    bool first = true;
    Request next{};
    while (receive(next)) {
      const auto request_id = next.request_id;
      {
        std::lock_guard lock(mail.publication);
        if (failed)
          break;
        require(first || request_id > mail.latest, "expected increasing request_id");
        first = false;
        mail.latest = request_id;
        mail.synchronous = !next.bake_object.empty() || !next.lease.empty();
        mail.pending = std::move(next);
      }
      {
        std::lock_guard lock(mail.lifecycle);
        if (mail.running && mail.running_id != request_id)
          mail.running->cancel(true);
      }
      mail.ready.notify_one();
      std::unique_lock lock(mail.publication);
      mail.ready.wait(lock, [&] { return !mail.synchronous || failed; });
      if (failed)
        break;
    }
  } catch (...) {
    input_error = std::current_exception();
  }
  {
    std::lock_guard lock(mail.publication);
    mail.closed = true;
  }
  mail.ready.notify_one();
  controller.join();
  if (session)
    session->set_output_driver(nullptr);
  if (failed)
    std::rethrow_exception(failed);
  if (input_error)
    std::rethrow_exception(input_error);
  return 0;
}
} // namespace ba
