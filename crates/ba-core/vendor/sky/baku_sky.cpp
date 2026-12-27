// SPDX-License-Identifier: GPL-2.0-or-later
#include "sky_nishita.h"

extern "C" float ba_sky_nishita(int model,
                                float *xyz,
                                int width,
                                int height,
                                const float *parameters,
                                float *sun_bottom,
                                float *sun_top)
{
  const float elevation = parameters[0], diameter = parameters[1], altitude = parameters[2];
  const float air = parameters[3], aerosol = parameters[4], ozone = parameters[5];
  if (model == 2) {
    SKY_single_scattering_precompute_texture(
        xyz, 3, width, height, elevation, altitude, air, aerosol, ozone);
    SKY_single_scattering_precompute_sun(
        elevation, diameter, altitude, air, aerosol, sun_bottom, sun_top);
  }
  else {
    SKY_multiple_scattering_precompute_texture(
        xyz, 3, width, height, elevation, altitude, air, aerosol, ozone);
    SKY_multiple_scattering_precompute_sun(
        elevation, diameter, altitude, air, aerosol, ozone, sun_bottom, sun_top);
  }
  return -SKY_earth_intersection_angle(altitude);
}
