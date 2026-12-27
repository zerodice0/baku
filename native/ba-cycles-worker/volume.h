#pragma once
#include "bsg_reader.h"
#include "volume_binding.h"
namespace ba
{
int inspect_vdb_file(const char *path);
int inspect_vdb_bounds();
ccl::Geometry *sync_volume(ccl::Scene &, Store &, Reader &, ccl::Geometry *node,
                           bool changed, ccl::Shader *&shader, float seconds);
}
