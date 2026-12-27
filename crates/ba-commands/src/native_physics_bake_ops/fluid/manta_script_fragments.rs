// SPDX-FileCopyrightText: 2016 Blender Authors
// SPDX-License-Identifier: GPL-2.0-or-later

// Mantaflow standalone fragments from Blender intern/mantaflow/intern/strings.

const FLUID_ADAPT_TIME_STEP: &str = r#"
def fluid_adapt_time_step_$ID$():
    mantaMsg('Fluid adapt time step')
    
    # time params are animatable
    s$ID$.frameLength = frameLength_s$ID$
    s$ID$.cfl         = cflCond_s$ID$
    s$ID$.timestepMin  = s$ID$.frameLength / max(1, timestepsMax_s$ID$)
    s$ID$.timestepMax  = s$ID$.frameLength / max(1, timestepsMin_s$ID$)
    
    # ensure that vel grid is full (remember: adaptive domain can reallocate solver)
    copyRealToVec3(sourceX=x_vel_s$ID$, sourceY=y_vel_s$ID$, sourceZ=z_vel_s$ID$, target=vel_s$ID$)
    maxVel_s$ID$ = vel_s$ID$.getMax() if vel_s$ID$ else 0
    if using_adaptTime_s$ID$:
        mantaMsg('Adapt timestep, maxvel: ' + str(maxVel_s$ID$))
        s$ID$.adaptTimestep(maxVel_s$ID$)
"#;

const FLUID_ALLOC: &str = r#"
mantaMsg('Fluid alloc data')
flags_s$ID$       = s$ID$.create(FlagGrid, name='$NAME_FLAGS$')
vel_s$ID$         = s$ID$.create(MACGrid, name='$NAME_VELOCITY$', sparse=True)
velTmp_s$ID$      = s$ID$.create(MACGrid, name='$NAME_VELOCITYTMP$', sparse=True)
x_vel_s$ID$       = s$ID$.create(RealGrid, name='$NAME_VELOCITY_X$')
y_vel_s$ID$       = s$ID$.create(RealGrid, name='$NAME_VELOCITY_Y$')
z_vel_s$ID$       = s$ID$.create(RealGrid, name='$NAME_VELOCITY_Z$')
pressure_s$ID$    = s$ID$.create(RealGrid, name='$NAME_PRESSURE$')
phiObs_s$ID$      = s$ID$.create(LevelsetGrid, name='$NAME_PHIOBS$')
phiSIn_s$ID$      = s$ID$.create(LevelsetGrid, name='$NAME_PHISIN$') # helper for static flow objects
phiIn_s$ID$       = s$ID$.create(LevelsetGrid, name='$NAME_PHIIN$')
phiOut_s$ID$      = s$ID$.create(LevelsetGrid, name='$NAME_PHIOUT$')
forces_s$ID$      = s$ID$.create(Vec3Grid, name='$NAME_FORCES$')
x_force_s$ID$     = s$ID$.create(RealGrid, name='$NAME_FORCES_X$')
y_force_s$ID$     = s$ID$.create(RealGrid, name='$NAME_FORCES_Y$')
z_force_s$ID$     = s$ID$.create(RealGrid, name='$NAME_FORCES_Z$')
obvel_s$ID$       = None

# Set some initial values
phiObs_s$ID$.setConst(9999)
phiSIn_s$ID$.setConst(9999)
phiIn_s$ID$.setConst(9999)
phiOut_s$ID$.setConst(9999)

# Keep track of important objects in dict to load them later on
fluid_data_dict_final_s$ID$  = { 'vel' : vel_s$ID$ }
fluid_data_dict_resume_s$ID$ = { 'phiObs' : phiObs_s$ID$, 'phiIn' : phiIn_s$ID$, 'phiOut' : phiOut_s$ID$, 'flags' : flags_s$ID$, 'velTmp' : velTmp_s$ID$ }
"#;

const FLUID_ALLOC_FRACTIONS: &str = r#"
mantaMsg('Allocating fractions data')
fractions_s$ID$ = s$ID$.create(MACGrid, name='$NAME_FRACTIONS$')
"#;

const FLUID_ALLOC_GUIDING: &str = r#"
mantaMsg('Allocating guiding data')
velT_s$ID$        = s$ID$.create(MACGrid, name='$NAME_VELT$')
weightGuide_s$ID$ = s$ID$.create(RealGrid, name='$NAME_WEIGHTGUIDE$')
numGuides_s$ID$   = s$ID$.create(RealGrid, name='$NAME_NUMGUIDES$')
phiGuideIn_s$ID$  = s$ID$.create(LevelsetGrid, name='$NAME_PHIGUIDEIN$')
guidevelC_s$ID$   = s$ID$.create(Vec3Grid, name='$NAME_GUIDEVELC$')
x_guidevel_s$ID$  = s$ID$.create(RealGrid, name='$NAME_GUIDEVEL_X$')
y_guidevel_s$ID$  = s$ID$.create(RealGrid, name='$NAME_GUIDEVEL_Y$')
z_guidevel_s$ID$  = s$ID$.create(RealGrid, name='$NAME_GUIDEVEL_Z$')

# Final guide vel grid needs to have independent size
guidevel_sg$ID$   = sg$ID$.create(MACGrid, name='$NAME_VELOCITY_GUIDE$')

# Keep track of important objects in dict to load them later on
fluid_guiding_dict_s$ID$ = { 'guidevel' : guidevel_sg$ID$ }
"#;

const FLUID_ALLOC_INVEL: &str = r#"
mantaMsg('Allocating initial velocity data')
invelC_s$ID$  = s$ID$.create(VecGrid, name='$NAME_INVELC$')
x_invel_s$ID$ = s$ID$.create(RealGrid, name='$NAME_INVEL_X$')
y_invel_s$ID$ = s$ID$.create(RealGrid, name='$NAME_INVEL_Y$')
z_invel_s$ID$ = s$ID$.create(RealGrid, name='$NAME_INVEL_Z$')
"#;

const FLUID_ALLOC_OBSTACLE: &str = r#"
mantaMsg('Allocating obstacle data')
numObs_s$ID$     = s$ID$.create(RealGrid, name='$NAME_NUMOBS$')
phiObsSIn_s$ID$  = s$ID$.create(LevelsetGrid, name='$NAME_PHIOBSSIN$') # helper for static obstacle objects
phiObsIn_s$ID$   = s$ID$.create(LevelsetGrid, name='$NAME_PHIOBSIN$')
obvel_s$ID$      = s$ID$.create(MACGrid, name='$NAME_OBVEL$')
obvelC_s$ID$     = s$ID$.create(Vec3Grid, name='$NAME_OBVELC$')
x_obvel_s$ID$    = s$ID$.create(RealGrid, name='$NAME_OBVEL_X$')
y_obvel_s$ID$    = s$ID$.create(RealGrid, name='$NAME_OBVEL_Y$')
z_obvel_s$ID$    = s$ID$.create(RealGrid, name='$NAME_OBVEL_Z$')

# Set some initial values
phiObsSIn_s$ID$.setConst(9999)
phiObsIn_s$ID$.setConst(9999)

if 'fluid_data_dict_resume_s$ID$' in globals():
    fluid_data_dict_resume_s$ID$.update(phiObsIn=phiObsIn_s$ID$)
"#;

const FLUID_ALLOC_OUTFLOW: &str = r#"
mantaMsg('Allocating outflow data')
phiOutSIn_s$ID$ = s$ID$.create(LevelsetGrid, name='$NAME_PHIOUTSIN$') # helper for static outflow objects
phiOutIn_s$ID$  = s$ID$.create(LevelsetGrid, name='$NAME_PHIOUTIN$')

# Set some initial values
phiOutSIn_s$ID$.setConst(9999)
phiOutIn_s$ID$.setConst(9999)

if 'fluid_data_dict_resume_s$ID$' in globals():
    fluid_data_dict_resume_s$ID$.update(phiOutIn=phiOutIn_s$ID$)
"#;

const FLUID_CACHE_HELPER: &str = r#"
def fluid_cache_get_framenr_formatted_$ID$(framenr):
    return str(framenr).zfill(4) if framenr >= 0 else str(framenr).zfill(5)
"#;

const FLUID_FILE_IMPORT: &str = r#"
def fluid_file_import_s$ID$(dict, path, framenr, file_format, file_name=None):
    mantaMsg('Fluid file import, frame: ' + str(framenr))
    try:
        framenr = fluid_cache_get_framenr_formatted_$ID$(framenr)
        # New cache: Try to load the data from a single file
        loadCombined = 0
        if file_name is not None:
            file = os.path.join(path, file_name + '_' + framenr + file_format)
            if os.path.isfile(file):
                if file_format == '.vdb':
                    loadCombined = load(name=file, objects=list(dict.values()), worldSize=domainSize_s$ID$)
                elif file_format == '.bobj.gz' or file_format == '.obj':
                    for name, object in dict.items():
                        if os.path.isfile(file):
                            loadCombined = object.load(file)
        
        # Old cache: Try to load the data from separate files, i.e. per object with the object based load() function
        if not loadCombined:
            for name, object in dict.items():
                file = os.path.join(path, name + '_' + framenr + file_format)
                if os.path.isfile(file):
                    loadCombined = object.load(file)
        
        if not loadCombined:
            mantaMsg('Could not load file ' + str(file))
    
    except Exception as e:
        mantaMsg('Exception in Python fluid file import: ' + str(e))
        pass # Just skip file load errors for now
"#;

const FLUID_LOAD_GUIDING: &str = r#"
def fluid_load_guiding_$ID$(path, framenr, file_format):
    mantaMsg('Fluid load guiding, frame ' + str(framenr))
    guidevel_sg$ID$.setName('$NAME_VELOCITY_GUIDE$')
    fluid_file_import_s$ID$(dict=fluid_guiding_dict_s$ID$, path=path, framenr=framenr, file_format=file_format, file_name=file_guiding_s$ID$)
    
    copyVec3ToReal(source=guidevel_sg$ID$, targetX=x_guidevel_s$ID$, targetY=y_guidevel_s$ID$, targetZ=z_guidevel_s$ID$)
"#;

const FLUID_POST_STEP: &str = r#"
def fluid_post_step_$ID$():
    mantaMsg('Fluid post step')
    
    # Copy vel grid to reals grids (which Blender internal will in turn use for vel access)
    copyVec3ToReal(source=vel_s$ID$, targetX=x_vel_s$ID$, targetY=y_vel_s$ID$, targetZ=z_vel_s$ID$)
    if using_guiding_s$ID$:
        copyVec3ToReal(source=guidevel_sg$ID$, targetX=x_guidevel_s$ID$, targetY=y_guidevel_s$ID$, targetZ=z_guidevel_s$ID$)
"#;

const FLUID_PRE_STEP: &str = r#"
def fluid_pre_step_$ID$():
    mantaMsg('Fluid pre step')
    
    phiObs_s$ID$.setConst(9999)
    phiOut_s$ID$.setConst(9999)
    
    # Main vel grid is copied in adapt time step function
    
    if using_obstacle_s$ID$:
        # Average out velocities from multiple obstacle objects at one cell
        x_obvel_s$ID$.safeDivide(numObs_s$ID$)
        y_obvel_s$ID$.safeDivide(numObs_s$ID$)
        z_obvel_s$ID$.safeDivide(numObs_s$ID$)
        copyRealToVec3(sourceX=x_obvel_s$ID$, sourceY=y_obvel_s$ID$, sourceZ=z_obvel_s$ID$, target=obvelC_s$ID$)
    
    if using_invel_s$ID$:
        copyRealToVec3(sourceX=x_invel_s$ID$, sourceY=y_invel_s$ID$, sourceZ=z_invel_s$ID$, target=invelC_s$ID$)
    
    if using_guiding_s$ID$:
        weightGuide_s$ID$.multConst(0)
        weightGuide_s$ID$.addConst(alpha_sg$ID$)
        interpolateMACGrid(source=guidevel_sg$ID$, target=velT_s$ID$)
        velT_s$ID$.multConst(vec3(gamma_sg$ID$))
    
    x_force_s$ID$.multConst(scaleSpeedFrames_s$ID$)
    y_force_s$ID$.multConst(scaleSpeedFrames_s$ID$)
    z_force_s$ID$.multConst(scaleSpeedFrames_s$ID$)
    copyRealToVec3(sourceX=x_force_s$ID$, sourceY=y_force_s$ID$, sourceZ=z_force_s$ID$, target=forces_s$ID$)
    
    # If obstacle has velocity, i.e. is a moving obstacle, switch to dynamic preconditioner
    if using_smoke_s$ID$ and using_obstacle_s$ID$ and obvelC_s$ID$.getMax() > 0:
        mantaMsg('Using dynamic preconditioner')
        preconditioner_s$ID$ = PcMGDynamic
    else:
        mantaMsg('Using static preconditioner')
        preconditioner_s$ID$ = PcMGStatic
"#;

const FLUID_SOLVER: &str = r#"
mantaMsg('Solver base')
s$ID$ = Solver(name='solver_base$ID$', gridSize=gs_s$ID$, dim=dim_s$ID$)
"#;

const FLUID_SOLVER_GUIDING: &str = r#"
mantaMsg('Solver guiding')
sg$ID$ = Solver(name='solver_guiding$ID$', gridSize=gs_sg$ID$)
"#;

const FLUID_SOLVER_MESH: &str = r#"
mantaMsg('Solver mesh')
sm$ID$ = Solver(name='solver_mesh$ID$', gridSize=gs_sm$ID$)
"#;

const FLUID_SOLVER_NOISE: &str = r#"
mantaMsg('Solver noise')
sn$ID$ = Solver(name='solver_noise$ID$', gridSize=gs_sn$ID$)
"#;

const FLUID_SOLVER_PARTICLES: &str = r#"
mantaMsg('Solver particles')
sp$ID$ = Solver(name='solver_particles$ID$', gridSize=gs_sp$ID$)
"#;

const FLUID_SOLVER_VISCOSITY: &str = r#"
mantaMsg('Solver viscosity')
sv$ID$ = Solver(name='solver_viscosity$ID$', gridSize=gs_sv$ID$, dim=dim_s$ID$)
"#;

const FLUID_STANDALONE: &str = r#"
gui = None
if (GUI):
    gui=Gui()
    gui.show()
    gui.pause()

cache_resumable       = $CACHE_RESUMABLE$
cache_dir             = '$CACHE_DIR$'
file_format_data      = '$CACHE_DATA_FORMAT$'
file_format_mesh      = '$CACHE_MESH_FORMAT$'

# How many frame to load from cache
from_cache_count = 100

loop_count = 0
while current_frame_s$ID$ <= end_frame_s$ID$:
    
    # Load already simulated data from cache:
    if loop_count < from_cache_count:
        load_data(current_frame_s$ID$, cache_resumable)
    
    # Otherwise simulate new data
    else:
        while(s$ID$.frame <= current_frame_s$ID$):
            if using_adaptTime_s$ID$:
                fluid_adapt_time_step_$ID$()
            step(current_frame_s$ID$)
    
    current_frame_s$ID$ += 1
    loop_count += 1
    
    if gui:
        gui.pause()
"#;

const FLUID_TIME_STEPPING: &str = r#"
mantaMsg('Fluid adaptive time stepping')
s$ID$.frameLength  = frameLength_s$ID$
s$ID$.timestepMin  = s$ID$.frameLength / max(1, timestepsMax_s$ID$)
s$ID$.timestepMax  = s$ID$.frameLength / max(1, timestepsMin_s$ID$)
s$ID$.cfl          = cflCond_s$ID$
s$ID$.timePerFrame = timePerFrame_s$ID$
s$ID$.timestep     = dt0_s$ID$
s$ID$.timeTotal    = timeTotal_s$ID$
#mantaMsg('timestep: ' + str(s$ID$.timestep) + ' // timPerFrame: ' + str(s$ID$.timePerFrame) + ' // frameLength: ' + str(s$ID$.frameLength) + ' // timeTotal: ' + str(s$ID$.timeTotal) )
"#;

const FLUID_VARIABLES: &str = r#"
mantaMsg('Fluid variables')
dim_s$ID$     = $SOLVER_DIM$
res_s$ID$     = $RES$
gravity_s$ID$ = vec3($GRAVITY_X$, $GRAVITY_Y$, $GRAVITY_Z$) # in SI unit (e.g. m/s^2)
gs_s$ID$      = vec3($RESX$, $RESY$, $RESZ$)
maxVel_s$ID$  = 0

domainClosed_s$ID$     = $DOMAIN_CLOSED$
boundConditions_s$ID$  = '$BOUND_CONDITIONS$'
boundaryWidth_s$ID$    = $BOUNDARY_WIDTH$
deleteInObstacle_s$ID$ = $DELETE_IN_OBSTACLE$

using_smoke_s$ID$        = $USING_SMOKE$
using_liquid_s$ID$       = $USING_LIQUID$
using_noise_s$ID$        = $USING_NOISE$
using_adaptTime_s$ID$    = $USING_ADAPTIVETIME$
using_obstacle_s$ID$     = $USING_OBSTACLE$
using_guiding_s$ID$      = $USING_GUIDING$
using_fractions_s$ID$    = $USING_FRACTIONS$
using_invel_s$ID$        = $USING_INVEL$
using_outflow_s$ID$      = $USING_OUTFLOW$
using_sndparts_s$ID$     = $USING_SNDPARTS$
using_speedvectors_s$ID$ = $USING_SPEEDVECTORS$
using_diffusion_s$ID$    = $USING_DIFFUSION$

# Fluid time params
timeScale_s$ID$    = $TIME_SCALE$
timeTotal_s$ID$    = $TIME_TOTAL$
timePerFrame_s$ID$ = $TIME_PER_FRAME$

# In Blender fluid.c: frame_length = DT_DEFAULT * (25.0 / fps) * time_scale
# with DT_DEFAULT = 0.1
frameLength_s$ID$ = $FRAME_LENGTH$
frameLengthUnscaled_s$ID$ = frameLength_s$ID$ / timeScale_s$ID$
frameLengthRaw_s$ID$ = 0.1 * 25 # dt = 0.1 at 25 fps

dt0_s$ID$          = $DT$
cflCond_s$ID$      = $CFL$
timestepsMin_s$ID$ = $TIMESTEPS_MIN$
timestepsMax_s$ID$ = $TIMESTEPS_MAX$

# Start and stop for simulation
current_frame_s$ID$ = $CURRENT_FRAME$
start_frame_s$ID$   = $START_FRAME$
end_frame_s$ID$     = $END_FRAME$

# Fluid diffusion / viscosity
domainSize_s$ID$ = $FLUID_DOMAIN_SIZE$ # longest domain side in meters
kinViscosity_s$ID$ = $FLUID_VISCOSITY$ / (domainSize_s$ID$*domainSize_s$ID$) # kinematic viscosity in m^2/s

# Factors to convert Blender units to Manta units
ratioMetersToRes_s$ID$ = float(domainSize_s$ID$) / float(res_s$ID$) # [meters / cells]
mantaMsg('1 Mantaflow cell is ' + str(ratioMetersToRes_s$ID$) + ' Blender length units long.')

ratioResToBLength_s$ID$ = float(res_s$ID$) / float(domainSize_s$ID$) # [cells / blength] (blength: cm, m, or km, ... )
mantaMsg('1 Blender length unit is ' + str(ratioResToBLength_s$ID$) + ' Mantaflow cells long.')

ratioBTimeToTimestep_s$ID$ = float(1) / float(frameLengthRaw_s$ID$) # the time within 1 blender time unit, see also fluid.c
mantaMsg('1 Blender time unit is ' + str(ratioBTimeToTimestep_s$ID$) + ' Mantaflow time units long.')

ratioFrameToFramelength_s$ID$ = float(1) / float(frameLengthUnscaled_s$ID$ ) # the time within 1 frame
mantaMsg('frame / frameLength is ' + str(ratioFrameToFramelength_s$ID$) + ' Mantaflow time units long.')

scaleAcceleration_s$ID$ = ratioResToBLength_s$ID$ * (ratioBTimeToTimestep_s$ID$**2)# [meters/btime^2] to [cells/timestep^2] (btime: sec, min, or h, ...)
mantaMsg('scaleAcceleration is ' + str(scaleAcceleration_s$ID$))

scaleSpeedFrames_s$ID$ = ratioResToBLength_s$ID$ * ratioFrameToFramelength_s$ID$ # [blength/frame] to [cells/frameLength]
mantaMsg('scaleSpeed is ' + str(scaleSpeedFrames_s$ID$))

gravity_s$ID$ *= scaleAcceleration_s$ID$ # scale from world acceleration to cell based acceleration

# OpenVDB options
vdbCompression_s$ID$ = $COMPRESSION_OPENVDB$
vdbPrecision_s$ID$ = $PRECISION_OPENVDB$
vdbClip_s$ID$ = $CLIP_OPENVDB$

# Cache file names
file_data_s$ID$ = '$NAME_DATA$'
file_noise_s$ID$ = '$NAME_NOISE$'
file_mesh_s$ID$ = '$NAME_MESH$'
file_meshvel_s$ID$ = '$NAME_MESH$'
file_particles_s$ID$ = '$NAME_PARTICLES$'
file_guiding_s$ID$ = '$NAME_GUIDING$'"#;

const FLUID_VARIABLES_GUIDING: &str = r#"
mantaMsg('Fluid variables guiding')
gs_sg$ID$   = vec3($GUIDING_RESX$, $GUIDING_RESY$, $GUIDING_RESZ$)

alpha_sg$ID$ = $GUIDING_ALPHA$
beta_sg$ID$  = $GUIDING_BETA$
gamma_sg$ID$ = $GUIDING_FACTOR$
tau_sg$ID$   = 1.0
sigma_sg$ID$ = 0.99/tau_sg$ID$
theta_sg$ID$ = 1.0
"#;

const FLUID_VARIABLES_MESH: &str = r#"
mantaMsg('Fluid variables mesh')
upres_sm$ID$  = $MESH_SCALE$
gs_sm$ID$     = vec3(upres_sm$ID$*gs_s$ID$.x, upres_sm$ID$*gs_s$ID$.y, upres_sm$ID$*gs_s$ID$.z)
"#;

const FLUID_VARIABLES_NOISE: &str = r#"
mantaMsg('Fluid variables noise')
upres_sn$ID$  = $NOISE_SCALE$
gs_sn$ID$     = vec3(upres_sn$ID$*gs_s$ID$.x, upres_sn$ID$*gs_s$ID$.y, upres_sn$ID$*gs_s$ID$.z)
"#;

const FLUID_VARIABLES_PARTICLES: &str = r#"
mantaMsg('Fluid variables particles')
upres_sp$ID$  = $PARTICLE_SCALE$
gs_sp$ID$     = vec3(upres_sp$ID$*gs_s$ID$.x, upres_sp$ID$*gs_s$ID$.y, upres_sp$ID$*gs_s$ID$.z)
"#;

const FLUID_VARIABLES_VISCOSITY: &str = r#"
gs_sv$ID$    = vec3($RESX$*2, $RESY$*2, $RESZ$*2)
"#;

const HEADER_GRIDINIT: &str = r#"
######################################################################
## DOMAIN INIT
######################################################################
"#;

const HEADER_GRIDS: &str = r#"
######################################################################
## GRIDS
######################################################################
"#;

const HEADER_IMPORT: &str = r#"
######################################################################
## IMPORT
######################################################################
"#;

const HEADER_LIBRARIES: &str = r#"
######################################################################
## LIBRARIES
######################################################################
"#;

const HEADER_MAIN: &str = r#"
######################################################################
## MAIN
######################################################################
"#;

const HEADER_PREPOST: &str = r#"
######################################################################
## PRE/POST STEPS
######################################################################
"#;

const HEADER_SOLVERS: &str = r#"
######################################################################
## SOLVERS
######################################################################
"#;

const HEADER_STEPS: &str = r#"
######################################################################
## STEPS
######################################################################
"#;

const HEADER_TIME: &str = r#"
######################################################################
## ADAPTIVE TIME
######################################################################
"#;

const HEADER_VARIABLES: &str = r#"
######################################################################
## VARIABLES
######################################################################
"#;

const LIQUID_ADAPTIVE_STEP: &str = r#"
def liquid_adaptive_step_$ID$(framenr):
    mantaMsg('Manta step, frame ' + str(framenr))
    s$ID$.frame = framenr
    
    fluid_pre_step_$ID$()
    
    flags_s$ID$.initDomain(boundaryWidth=1 if using_fractions_s$ID$ else 0, phiWalls=phiObs_s$ID$, outflow=boundConditions_s$ID$)
    
    if using_obstacle_s$ID$:
        mantaMsg('Extrapolating object velocity')
        # ensure velocities inside of obs object, slightly add obvels outside of obs object
        # extrapolate with phiObsIn before joining (static) phiObsSIn grid to prevent flows into static obs
        extrapolateVec3Simple(vel=obvelC_s$ID$, phi=phiObsIn_s$ID$, distance=6, inside=True)
        extrapolateVec3Simple(vel=obvelC_s$ID$, phi=phiObsIn_s$ID$, distance=3, inside=False)
        resampleVec3ToMac(source=obvelC_s$ID$, target=obvel_s$ID$)
        
        mantaMsg('Initializing obstacle levelset')
        phiObsIn_s$ID$.join(phiObsSIn_s$ID$) # Join static obstacle map
        phiObsIn_s$ID$.floodFill(boundaryWidth=1)
        extrapolateLsSimple(phi=phiObsIn_s$ID$, distance=6, inside=True)
        extrapolateLsSimple(phi=phiObsIn_s$ID$, distance=3, inside=False)
        phiObs_s$ID$.join(phiObsIn_s$ID$)
        
        # Additional sanity check: fill holes in phiObs which can result after joining with phiObsIn
        phiObs_s$ID$.floodFill(boundaryWidth=2 if using_fractions_s$ID$ else 1)
        extrapolateLsSimple(phi=phiObs_s$ID$, distance=6, inside=True)
        extrapolateLsSimple(phi=phiObs_s$ID$, distance=3)
    
    mantaMsg('Initializing fluid levelset')
    phiIn_s$ID$.join(phiSIn_s$ID$) # Join static flow map
    extrapolateLsSimple(phi=phiIn_s$ID$, distance=6, inside=True)
    extrapolateLsSimple(phi=phiIn_s$ID$, distance=3)
    phi_s$ID$.join(phiIn_s$ID$)
    
    if using_outflow_s$ID$:
        phiOutIn_s$ID$.join(phiOutSIn_s$ID$) # Join static outflow map
        phiOut_s$ID$.join(phiOutIn_s$ID$)
    
    if using_fractions_s$ID$:
        updateFractions(flags=flags_s$ID$, phiObs=phiObs_s$ID$, fractions=fractions_s$ID$, boundaryWidth=boundaryWidth_s$ID$, fracThreshold=fracThreshold_s$ID$)
    setObstacleFlags(flags=flags_s$ID$, phiObs=phiObs_s$ID$, phiOut=phiOut_s$ID$, fractions=fractions_s$ID$, phiIn=phiIn_s$ID$)
    
    if using_obstacle_s$ID$:
        # TODO(sebbas): Enable flags check again, currently produces unstable particle behavior
        phi_s$ID$.subtract(o=phiObsIn_s$ID$) #, flags=flags_s$ID$, subtractType=FlagObstacle)
    
    # add initial velocity: set invel as source grid to ensure const vels in inflow region, sampling makes use of this
    if using_invel_s$ID$:
        extrapolateVec3Simple(vel=invelC_s$ID$, phi=phiIn_s$ID$, distance=6, inside=True)
        # Using cell centered invels, a false isMAC flag ensures correct interpolation
        pVel_pp$ID$.setSource(grid=invelC_s$ID$, isMAC=False)
    # reset pvel grid source before sampling new particles - ensures that new particles are initialized with 0 velocity
    else:
        pVel_pp$ID$.setSource(grid=None, isMAC=False)
    
    pp_s$ID$.maxParticles = maxSysParticles_s$ID$ # remember, 0 means no particle cap
    sampleLevelsetWithParticles(phi=phiIn_s$ID$, flags=flags_s$ID$, parts=pp_s$ID$, discretization=particleNumber_s$ID$, randomness=randomness_s$ID$)
    flags_s$ID$.updateFromLevelset(phi_s$ID$)
    
    mantaMsg('Liquid step / s$ID$.frame: ' + str(s$ID$.frame))
    liquid_step_$ID$()
    
    s$ID$.step()
    
    fluid_post_step_$ID$()
"#;

const LIQUID_ALLOC: &str = r#"
mantaMsg('Liquid alloc')
phiParts_s$ID$   = s$ID$.create(LevelsetGrid, name='$NAME_PHIPARTS$')
phi_s$ID$        = s$ID$.create(LevelsetGrid, name='$NAME_PHI$')
phiTmp_s$ID$     = s$ID$.create(LevelsetGrid, name='$NAME_PHITMP$')
velOld_s$ID$     = s$ID$.create(MACGrid, name='$NAME_VELOLD$')
velParts_s$ID$   = s$ID$.create(MACGrid, name='$NAME_VELPARTS$')
mapWeights_s$ID$ = s$ID$.create(MACGrid, name='$NAME_MAPWEIGHTS$')
fractions_s$ID$  = None # allocated dynamically
curvature_s$ID$  = None

pp_s$ID$         = s$ID$.create(BasicParticleSystem, name='$NAME_PARTS$')
pVel_pp$ID$      = pp_s$ID$.create(PdataVec3, name='$NAME_PARTSVELOCITY$')

pCx_pp$ID$       = None
pCy_pp$ID$       = None
pCz_pp$ID$       = None
if using_apic_s$ID$:
    pCx_pp$ID$   = pp_s$ID$.create(PdataVec3)
    pCy_pp$ID$   = pp_s$ID$.create(PdataVec3)
    pCz_pp$ID$   = pp_s$ID$.create(PdataVec3)

# Acceleration data for particle nbs
pindex_s$ID$     = s$ID$.create(ParticleIndexSystem, name='$NAME_PINDEX$')
gpi_s$ID$        = s$ID$.create(IntGrid, name='$NAME_GPI$')

# Keep track of important objects in dict to load them later on
liquid_data_dict_final_s$ID$ = { 'pVel' : pVel_pp$ID$, 'pp' : pp_s$ID$ }
liquid_data_dict_resume_s$ID$ = { 'phiParts' : phiParts_s$ID$, 'phi' : phi_s$ID$, 'phiTmp' : phiTmp_s$ID$ }
"#;

const LIQUID_ALLOC_MESH: &str = r#"
mantaMsg('Liquid alloc mesh')
phiParts_sm$ID$ = sm$ID$.create(LevelsetGrid, name='$NAME_PHIPARTS_MESH$')
phi_sm$ID$      = sm$ID$.create(LevelsetGrid, name='$NAME_PHI_MESH$')
pp_sm$ID$       = sm$ID$.create(BasicParticleSystem, name='$NAME_PP_MESH$')
flags_sm$ID$    = sm$ID$.create(FlagGrid, name='$NAME_FLAGS_MESH$')
mesh_sm$ID$     = sm$ID$.create(Mesh, name='$NAME_MESH$')

if using_speedvectors_s$ID$:
    mVel_mesh$ID$ = mesh_sm$ID$.create(MdataVec3, name='$NAME_VELOCITYVEC_MESH$')
    vel_sm$ID$    = sm$ID$.create(MACGrid, name='$NAME_VELOCITY_MESH$')

# Acceleration data for particle nbs
pindex_sm$ID$  = sm$ID$.create(ParticleIndexSystem, name='$NAME_PINDEX_MESH$')
gpi_sm$ID$     = sm$ID$.create(IntGrid, name='$NAME_GPI_MESH$')

# Set some initial values
phiParts_sm$ID$.setConst(9999)
phi_sm$ID$.setConst(9999)

# Keep track of important objects in dict to load them later on
liquid_mesh_dict_s$ID$ = { 'lMesh' : mesh_sm$ID$ }

if using_speedvectors_s$ID$:
    liquid_meshvel_dict_s$ID$ = { 'lVelMesh' : mVel_mesh$ID$ }
"#;

const LIQUID_ALLOC_PARTICLES: &str = r#"
ppSnd_sp$ID$         = sp$ID$.create(BasicParticleSystem, name='$NAME_PARTS_PARTICLES$')
pVelSnd_pp$ID$       = ppSnd_sp$ID$.create(PdataVec3, name='$NAME_PARTSVEL_PARTICLES$')
pForceSnd_pp$ID$     = ppSnd_sp$ID$.create(PdataVec3, name='$NAME_PARTSFORCE_PARTICLES$')
pLifeSnd_pp$ID$      = ppSnd_sp$ID$.create(PdataReal, name='$NAME_PARTSLIFE_PARTICLES$')
vel_sp$ID$           = sp$ID$.create(MACGrid, name='$NAME_VELOCITY_PARTICLES$')
flags_sp$ID$         = sp$ID$.create(FlagGrid, name='$NAME_FLAGS_PARTICLES$')
phi_sp$ID$           = sp$ID$.create(LevelsetGrid, name='$NAME_PHI_PARTICLES$')
phiObs_sp$ID$        = sp$ID$.create(LevelsetGrid, name='$NAME_PHIOBS_PARTICLES$')
phiOut_sp$ID$        = sp$ID$.create(LevelsetGrid, name='$NAME_PHIOUT_PARTICLES$')
normal_sp$ID$        = sp$ID$.create(VecGrid, name='$NAME_NORMAL_PARTICLES$')
neighborRatio_sp$ID$ = sp$ID$.create(RealGrid, name='$NAME_NEIGHBORRATIO_PARTICLES$')
trappedAir_sp$ID$    = sp$ID$.create(RealGrid, name='$NAME_TRAPPEDAIR_PARTICLES$')
waveCrest_sp$ID$     = sp$ID$.create(RealGrid, name='$NAME_WAVECREST_PARTICLES$')
kineticEnergy_sp$ID$ = sp$ID$.create(RealGrid, name='$NAME_KINETICENERGY_PARTICLES$')

# Set some initial values
phi_sp$ID$.setConst(9999)
phiObs_sp$ID$.setConst(9999)
phiOut_sp$ID$.setConst(9999)

# Keep track of important objects in dict to load them later on
liquid_particles_dict_final_s$ID$  = { 'pVelSnd' : pVelSnd_pp$ID$, 'pLifeSnd' : pLifeSnd_pp$ID$, 'ppSnd' : ppSnd_sp$ID$ }
liquid_particles_dict_resume_s$ID$ = { 'trappedAir' : trappedAir_sp$ID$, 'waveCrest' : waveCrest_sp$ID$, 'kineticEnergy' : kineticEnergy_sp$ID$ }
"#;

const LIQUID_ALLOC_VISCOSITY: &str = r#"
# Viscosity grids
volumes_s$ID$   = sv$ID$.create(RealGrid)
viscosity_s$ID$ = s$ID$.create(RealGrid)
viscosity_s$ID$.setConst(viscosityValue_s$ID$)
"#;

const LIQUID_INIT_PHI: &str = r#"
# Prepare domain
phi_s$ID$.initFromFlags(flags_s$ID$)
phiIn_s$ID$.initFromFlags(flags_s$ID$)
"#;

const LIQUID_LOAD_DATA: &str = r#"
def liquid_load_data_$ID$(path, framenr, file_format, resumable):
    mantaMsg('Liquid load data')
    dict = { **fluid_data_dict_final_s$ID$, **fluid_data_dict_resume_s$ID$, **liquid_data_dict_final_s$ID$, **liquid_data_dict_resume_s$ID$ } if resumable else { **fluid_data_dict_final_s$ID$, **liquid_data_dict_final_s$ID$ }
    fluid_file_import_s$ID$(dict=dict, path=path, framenr=framenr, file_format=file_format, file_name=file_data_s$ID$)
    
    copyVec3ToReal(source=vel_s$ID$, targetX=x_vel_s$ID$, targetY=y_vel_s$ID$, targetZ=z_vel_s$ID$)
"#;

const LIQUID_LOAD_MESH: &str = r#"
def liquid_load_mesh_$ID$(path, framenr, file_format):
    mantaMsg('Liquid load mesh')
    dict = liquid_mesh_dict_s$ID$
    fluid_file_import_s$ID$(dict=dict, path=path, framenr=framenr, file_format=file_format, file_name=file_mesh_s$ID$)

def liquid_load_meshvel_$ID$(path, framenr, file_format):
    mantaMsg('Liquid load meshvel')
    dict = liquid_meshvel_dict_s$ID$
    fluid_file_import_s$ID$(dict=dict, path=path, framenr=framenr, file_format=file_format, file_name=file_meshvel_s$ID$)
"#;

const LIQUID_LOAD_PARTICLES: &str = r#"
def liquid_load_particles_$ID$(path, framenr, file_format, resumable):
    mantaMsg('Liquid load particles')
    dict = { **liquid_particles_dict_final_s$ID$, **liquid_particles_dict_resume_s$ID$ } if resumable else { **liquid_particles_dict_final_s$ID$ }
    fluid_file_import_s$ID$(dict=dict, path=path, framenr=framenr, file_format=file_format, file_name=file_particles_s$ID$)
"#;

const LIQUID_STANDALONE: &str = r#"
# Helper function to call cache load functions
def load_data(frame, cache_resumable):
    liquid_load_data_$ID$(os.path.join(cache_dir, 'data'), frame, file_format_data, cache_resumable)
    if using_sndparts_s$ID$:
        liquid_load_particles_$ID$(os.path.join(cache_dir, 'particles'), frame, file_format_data, cache_resumable)
    if using_mesh_s$ID$:
        liquid_load_mesh_$ID$(os.path.join(cache_dir, 'mesh'), frame, file_format_mesh)
    if using_guiding_s$ID$:
        fluid_load_guiding_$ID$(os.path.join(cache_dir, 'guiding'), frame, file_format_data)

# Helper function to call step functions
def step(frame):
    liquid_adaptive_step_$ID$(frame)
    if using_mesh_s$ID$:
        liquid_step_mesh_$ID$()
    if using_sndparts_s$ID$:
        liquid_step_particles_$ID$()
"#;

const LIQUID_STEP: &str = r#"
def liquid_step_$ID$():
    mantaMsg('Liquid step')
    
    mantaMsg('Advecting particles')
    pp_s$ID$.advectInGrid(flags=flags_s$ID$, vel=vel_s$ID$, integrationMode=IntRK4, deleteInObstacle=deleteInObstacle_s$ID$, stopInObstacle=False, skipNew=True)
    
    mantaMsg('Pushing particles out of obstacles')
    if using_obstacle_s$ID$ and using_fractions_s$ID$ and fracDistance_s$ID$ > 0:
        # Optional: Increase distance between fluid and obstacles (only obstacles, not borders)
        pushOutofObs(parts=pp_s$ID$, flags=flags_s$ID$, phiObs=phiObsIn_s$ID$, thresh=fracDistance_s$ID$)
    pushOutofObs(parts=pp_s$ID$, flags=flags_s$ID$, phiObs=phiObs_s$ID$)
    
    # save original states for later (used during mesh / secondary particle creation)
    # but only save the state at the beginning of an adaptive frame
    if not s$ID$.timePerFrame:
        phiTmp_s$ID$.copyFrom(phi_s$ID$)
        velTmp_s$ID$.copyFrom(vel_s$ID$)
    
    mantaMsg('Advecting phi')
    advectSemiLagrange(flags=flags_s$ID$, vel=vel_s$ID$, grid=phi_s$ID$, order=1) # first order is usually enough
    mantaMsg('Advecting velocity')
    advectSemiLagrange(flags=flags_s$ID$, vel=vel_s$ID$, grid=vel_s$ID$, order=2)
    
    # create level set of particles
    gridParticleIndex(parts=pp_s$ID$, flags=flags_s$ID$, indexSys=pindex_s$ID$, index=gpi_s$ID$)
    unionParticleLevelset(parts=pp_s$ID$, indexSys=pindex_s$ID$, flags=flags_s$ID$, index=gpi_s$ID$, phi=phiParts_s$ID$, radiusFactor=radiusFactor_s$ID$)
    
    # combine level set of particles with grid level set
    phi_s$ID$.addConst(1.) # shrink slightly
    phi_s$ID$.join(phiParts_s$ID$)
    extrapolateLsSimple(phi=phi_s$ID$, distance=narrowBandWidth_s$ID$+2, inside=True)
    extrapolateLsSimple(phi=phi_s$ID$, distance=3)
    phi_s$ID$.setBoundNeumann(0) # make sure no particles are placed at outer boundary
    
    if not domainClosed_s$ID$ or using_outflow_s$ID$:
        resetOutflow(flags=flags_s$ID$, phi=phi_s$ID$, parts=pp_s$ID$, index=gpi_s$ID$, indexSys=pindex_s$ID$)
    flags_s$ID$.updateFromLevelset(phi_s$ID$)
    
    # combine particle velocities with advected grid velocities
    if using_apic_s$ID$:
        apicMapPartsToMAC(flags=flags_s$ID$, vel=vel_s$ID$, parts=pp_s$ID$, partVel=pVel_pp$ID$, cpx=pCx_pp$ID$, cpy=pCy_pp$ID$, cpz=pCz_pp$ID$)
    else:
        mapPartsToMAC(vel=velParts_s$ID$, flags=flags_s$ID$, velOld=velOld_s$ID$, parts=pp_s$ID$, partVel=pVel_pp$ID$, weight=mapWeights_s$ID$)
    
    extrapolateMACFromWeight(vel=velParts_s$ID$, distance=2, weight=mapWeights_s$ID$)
    combineGridVel(vel=velParts_s$ID$, weight=mapWeights_s$ID$, combineVel=vel_s$ID$, phi=phi_s$ID$, narrowBand=combineBandWidth_s$ID$, thresh=0)
    velOld_s$ID$.copyFrom(vel_s$ID$)
    
    # forces & pressure solve
    addGravity(flags=flags_s$ID$, vel=vel_s$ID$, gravity=gravity_s$ID$, scale=False)
    
    mantaMsg('Adding external forces')
    addForceField(flags=flags_s$ID$, vel=vel_s$ID$, force=forces_s$ID$)
    
    extrapolateMACSimple(flags=flags_s$ID$, vel=vel_s$ID$, distance=2, intoObs=True if using_fractions_s$ID$ else False)
    
    # vel diffusion / viscosity!
    if using_diffusion_s$ID$:
        mantaMsg('Viscosity')
        # diffusion param for solve = const * dt / dx^2
        alphaV = kinViscosity_s$ID$ * s$ID$.timestep * float(res_s$ID$*res_s$ID$)
        setWallBcs(flags=flags_s$ID$, vel=vel_s$ID$, obvel=None if using_fractions_s$ID$ else obvel_s$ID$, phiObs=phiObs_s$ID$, fractions=fractions_s$ID$)
        cgSolveDiffusion(flags_s$ID$, vel_s$ID$, alphaV)
        
        mantaMsg('Curvature')
        getLaplacian(laplacian=curvature_s$ID$, grid=phi_s$ID$)
        curvature_s$ID$.clamp(-1.0, 1.0)
    
    setWallBcs(flags=flags_s$ID$, vel=vel_s$ID$, obvel=None if using_fractions_s$ID$ else obvel_s$ID$, phiObs=phiObs_s$ID$, fractions=fractions_s$ID$)
    if using_viscosity_s$ID$:
        viscosity_s$ID$.setConst(viscosityValue_s$ID$)
        applyViscosity(flags=flags_s$ID$, phi=phi_s$ID$, vel=vel_s$ID$, volumes=volumes_s$ID$, viscosity=viscosity_s$ID$)
    
    setWallBcs(flags=flags_s$ID$, vel=vel_s$ID$, obvel=None if using_fractions_s$ID$ else obvel_s$ID$, phiObs=phiObs_s$ID$, fractions=fractions_s$ID$)
    if using_guiding_s$ID$:
        mantaMsg('Guiding and pressure')
        PD_fluid_guiding(vel=vel_s$ID$, velT=velT_s$ID$, flags=flags_s$ID$, phi=phi_s$ID$, curv=curvature_s$ID$, surfTens=surfaceTension_s$ID$, fractions=fractions_s$ID$, weight=weightGuide_s$ID$, blurRadius=beta_sg$ID$, pressure=pressure_s$ID$, tau=tau_sg$ID$, sigma=sigma_sg$ID$, theta=theta_sg$ID$, zeroPressureFixing=domainClosed_s$ID$)
    else:
        mantaMsg('Pressure')
        solvePressure(flags=flags_s$ID$, vel=vel_s$ID$, pressure=pressure_s$ID$, curv=curvature_s$ID$, surfTens=surfaceTension_s$ID$, fractions=fractions_s$ID$, obvel=obvel_s$ID$ if using_fractions_s$ID$ else None, zeroPressureFixing=domainClosed_s$ID$)
    
    extrapolateMACSimple(flags=flags_s$ID$, vel=vel_s$ID$, distance=4, intoObs=True if using_fractions_s$ID$ else False)
    setWallBcs(flags=flags_s$ID$, vel=vel_s$ID$, obvel=None if using_fractions_s$ID$ else obvel_s$ID$, phiObs=phiObs_s$ID$, fractions=fractions_s$ID$)
    
    if not using_fractions_s$ID$:
        extrapolateMACSimple(flags=flags_s$ID$, vel=vel_s$ID$)
    
    # set source grids for resampling, used in adjustNumber!
    pVel_pp$ID$.setSource(grid=vel_s$ID$, isMAC=True)
    adjustNumber(parts=pp_s$ID$, vel=vel_s$ID$, flags=flags_s$ID$, minParticles=minParticles_s$ID$, maxParticles=maxParticles_s$ID$, phi=phi_s$ID$, exclude=phiObs_s$ID$, radiusFactor=radiusFactor_s$ID$, narrowBand=adjustedNarrowBandWidth_s$ID$)
    
    if using_apic_s$ID$:
        apicMapMACGridToParts(partVel=pVel_pp$ID$, cpx=pCx_pp$ID$, cpy=pCy_pp$ID$, cpz=pCz_pp$ID$, parts=pp_s$ID$, vel=vel_s$ID$, flags=flags_s$ID$)
    else:
        flipVelocityUpdate(vel=vel_s$ID$, velOld=velOld_s$ID$, flags=flags_s$ID$, parts=pp_s$ID$, partVel=pVel_pp$ID$, flipRatio=flipRatio_s$ID$)
"#;

const LIQUID_STEP_MESH: &str = r#"
def liquid_step_mesh_$ID$():
    mantaMsg('Liquid step mesh')
    
    # no upres: just use the loaded grids
    if upres_sm$ID$ <= 1:
        phi_sm$ID$.copyFrom(phi_s$ID$)
    
    # with upres: recreate grids
    else:
        interpolateGrid(target=phi_sm$ID$, source=phi_s$ID$)
    
    # create surface
    pp_sm$ID$.readParticles(pp_s$ID$)
    gridParticleIndex(parts=pp_sm$ID$, flags=flags_sm$ID$, indexSys=pindex_sm$ID$, index=gpi_sm$ID$)
    
    if using_final_mesh_s$ID$:
        mantaMsg('Liquid using improved particle levelset')
        improvedParticleLevelset(pp_sm$ID$, pindex_sm$ID$, flags_sm$ID$, gpi_sm$ID$, phiParts_sm$ID$, meshRadiusFactor_s$ID$, smoothenPos_s$ID$, smoothenNeg_s$ID$, concaveLower_s$ID$, concaveUpper_s$ID$)
    else:
        mantaMsg('Liquid using union particle levelset')
        unionParticleLevelset(pp_sm$ID$, pindex_sm$ID$, flags_sm$ID$, gpi_sm$ID$, phiParts_sm$ID$, meshRadiusFactor_s$ID$)
    
    phi_sm$ID$.addConst(1.) # shrink slightly
    phi_sm$ID$.join(phiParts_sm$ID$)
    extrapolateLsSimple(phi=phi_sm$ID$, distance=narrowBandWidth_s$ID$+2, inside=True)
    extrapolateLsSimple(phi=phi_sm$ID$, distance=3)
    phi_sm$ID$.setBoundNeumann(0) # make sure no particles are placed at outer boundary
    
    # Vert vel vector needs to pull data from vel grid with correct dim
    if using_speedvectors_s$ID$:
        interpolateMACGrid(target=vel_sm$ID$, source=vel_s$ID$)
        mVel_mesh$ID$.setSource(grid=vel_sm$ID$, isMAC=True)
    
    # Set 0.5 boundary at walls + account for extra wall thickness in fractions mode + account for grid scaling:
    # E.g. at upres=1 we expect 1 cell border (or 2 with fractions), at upres=2 we expect 2 cell border (or 4 with fractions), etc.
    # Use -1 since setBound() starts counting at 0 (and additional -1 for fractions to account for solid/fluid interface cells)
    phi_sm$ID$.setBound(value=0.5, boundaryWidth=(upres_sm$ID$*2)-2 if using_fractions_s$ID$ else upres_sm$ID$-1)
    phi_sm$ID$.createMesh(mesh_sm$ID$)
"#;

const LIQUID_STEP_PARTICLES: &str = r#"
def liquid_step_particles_$ID$():
    mantaMsg('Secondary particles step')
    
    # no upres: just use the loaded grids
    if upres_sp$ID$ <= 1:
        vel_sp$ID$.copyFrom(velTmp_s$ID$)
        phiObs_sp$ID$.copyFrom(phiObs_s$ID$)
        phi_sp$ID$.copyFrom(phiTmp_s$ID$)
        phiOut_sp$ID$.copyFrom(phiOut_s$ID$)
    
    # with upres: recreate grids
    else:
        # create highres grids by interpolation
        interpolateMACGrid(target=vel_sp$ID$, source=velTmp_s$ID$)
        interpolateGrid(target=phiObs_sp$ID$, source=phiObs_s$ID$)
        interpolateGrid(target=phi_sp$ID$, source=phiTmp_s$ID$)
        interpolateGrid(target=phiOut_sp$ID$, source=phiOut_s$ID$)
    
    # phiIn not needed, bwidth to 0 because we are omitting flags.initDomain()
    setObstacleFlags(flags=flags_sp$ID$, phiObs=phiObs_sp$ID$, phiOut=phiOut_sp$ID$, phiIn=None, boundaryWidth=0)
    flags_sp$ID$.updateFromLevelset(levelset=phi_sp$ID$)
    
    # Actual secondary particle simulation
    flipComputeSecondaryParticlePotentials(potTA=trappedAir_sp$ID$, potWC=waveCrest_sp$ID$, potKE=kineticEnergy_sp$ID$, neighborRatio=neighborRatio_sp$ID$, flags=flags_sp$ID$, v=vel_sp$ID$, normal=normal_sp$ID$, phi=phi_sp$ID$, radius=pot_radius_sp$ID$, tauMinTA=tauMin_ta_sp$ID$, tauMaxTA=tauMax_ta_sp$ID$, tauMinWC=tauMin_wc_sp$ID$, tauMaxWC=tauMax_wc_sp$ID$, tauMinKE=tauMin_k_sp$ID$, tauMaxKE=tauMax_k_sp$ID$, scaleFromManta=ratioMetersToRes_s$ID$)
    flipSampleSecondaryParticles(mode='single', flags=flags_sp$ID$, v=vel_sp$ID$, pts_sec=ppSnd_sp$ID$, v_sec=pVelSnd_pp$ID$, l_sec=pLifeSnd_pp$ID$, lMin=lMin_sp$ID$, lMax=lMax_sp$ID$, potTA=trappedAir_sp$ID$, potWC=waveCrest_sp$ID$, potKE=kineticEnergy_sp$ID$, neighborRatio=neighborRatio_sp$ID$, c_s=c_s_sp$ID$, c_b=c_b_sp$ID$, k_ta=k_ta_sp$ID$, k_wc=k_wc_sp$ID$)
    flipUpdateSecondaryParticles(mode='linear', pts_sec=ppSnd_sp$ID$, v_sec=pVelSnd_pp$ID$, l_sec=pLifeSnd_pp$ID$, f_sec=pForceSnd_pp$ID$, flags=flags_sp$ID$, v=vel_sp$ID$, neighborRatio=neighborRatio_sp$ID$, radius=update_radius_sp$ID$, gravity=gravity_s$ID$, scale=False, k_b=k_b_sp$ID$, k_d=k_d_sp$ID$, c_s=c_s_sp$ID$, c_b=c_b_sp$ID$)
    if using_snd_pushout_sp$ID$:
        pushOutofObs(parts=ppSnd_sp$ID$, flags=flags_sp$ID$, phiObs=phiObs_sp$ID$, shift=1.0)
    flipDeleteParticlesInObstacle(pts=ppSnd_sp$ID$, flags=flags_sp$ID$) # delete particles inside obstacle and outflow cells
    
    # Print debug information in the console
    if 0:
        debugGridInfo(flags=flags_sp$ID$, grid=trappedAir_sp$ID$, name='Trapped Air')
        debugGridInfo(flags=flags_sp$ID$, grid=waveCrest_sp$ID$, name='Wave Crest')
        debugGridInfo(flags=flags_sp$ID$, grid=kineticEnergy_sp$ID$, name='Kinetic Energy')
"#;

const LIQUID_VARIABLES: &str = r#"
mantaMsg('Liquid variables')
narrowBandWidth_s$ID$         = 3
combineBandWidth_s$ID$        = narrowBandWidth_s$ID$ - 1
adjustedNarrowBandWidth_s$ID$ = $PARTICLE_BAND_WIDTH$ # only used in adjustNumber to control band width
particleNumber_s$ID$   = $PARTICLE_NUMBER$
minParticles_s$ID$     = $PARTICLE_MINIMUM$
maxParticles_s$ID$     = $PARTICLE_MAXIMUM$
radiusFactor_s$ID$     = $PARTICLE_RADIUS$
using_mesh_s$ID$       = $USING_MESH$
using_final_mesh_s$ID$ = $USING_IMPROVED_MESH$
using_fractions_s$ID$  = $USING_FRACTIONS$
using_apic_s$ID$       = $USING_APIC$
using_viscosity_s$ID$  = $USING_VISCOSITY$
fracThreshold_s$ID$    = $FRACTIONS_THRESHOLD$
fracDistance_s$ID$     = $FRACTIONS_DISTANCE$
flipRatio_s$ID$        = $FLIP_RATIO$
concaveUpper_s$ID$     = $MESH_CONCAVE_UPPER$
concaveLower_s$ID$     = $MESH_CONCAVE_LOWER$
meshRadiusFactor_s$ID$ = $MESH_PARTICLE_RADIUS$
smoothenPos_s$ID$      = $MESH_SMOOTHEN_POS$
smoothenNeg_s$ID$      = $MESH_SMOOTHEN_NEG$
randomness_s$ID$       = $PARTICLE_RANDOMNESS$
surfaceTension_s$ID$   = $LIQUID_SURFACE_TENSION$
maxSysParticles_s$ID$  = $PP_PARTICLE_MAXIMUM$
viscosityValue_s$ID$   = $VISCOSITY_VALUE$
"#;

const LIQUID_VARIABLES_PARTICLES: &str = r#"
tauMin_wc_sp$ID$ = $SNDPARTICLE_TAU_MIN_WC$
tauMax_wc_sp$ID$ = $SNDPARTICLE_TAU_MAX_WC$
tauMin_ta_sp$ID$ = $SNDPARTICLE_TAU_MIN_TA$
tauMax_ta_sp$ID$ = $SNDPARTICLE_TAU_MAX_TA$
tauMin_k_sp$ID$ = $SNDPARTICLE_TAU_MIN_K$
tauMax_k_sp$ID$ = $SNDPARTICLE_TAU_MAX_K$
k_wc_sp$ID$ = $SNDPARTICLE_K_WC$
k_ta_sp$ID$ = $SNDPARTICLE_K_TA$
k_b_sp$ID$ = $SNDPARTICLE_K_B$
k_d_sp$ID$ = $SNDPARTICLE_K_D$
lMin_sp$ID$ = $SNDPARTICLE_L_MIN$
lMax_sp$ID$ = $SNDPARTICLE_L_MAX$
c_s_sp$ID$ = 0.4   # classification constant for snd parts
c_b_sp$ID$ = 0.77  # classification constant for snd parts
pot_radius_sp$ID$ = $SNDPARTICLE_POTENTIAL_RADIUS$
update_radius_sp$ID$ = $SNDPARTICLE_UPDATE_RADIUS$
using_snd_pushout_sp$ID$ = $SNDPARTICLE_BOUNDARY_PUSHOUT$
"#;

const MANTA_IMPORT: &str = r#"from manta import *
from math import inf
import os.path, shutil, math, sys, gc, multiprocessing, platform, time

withMPBake = False # Bake files asynchronously
withMPSave = False # Save files asynchronously
isWindows = platform.system() != 'Darwin' and platform.system() != 'Linux'
# TODO(sebbas): Use this to simulate Windows multiprocessing (has default mode spawn)
#try:
#    multiprocessing.set_start_method('spawn')
#except:
#    pass
"#;

const SMOKE_ADAPTIVE_STEP: &str = r#"
def smoke_adaptive_step_$ID$(framenr):
    mantaMsg('Manta step, frame ' + str(framenr))
    s$ID$.frame = framenr
    
    fluid_pre_step_$ID$()
    
    flags_s$ID$.initDomain(boundaryWidth=0, phiWalls=phiObs_s$ID$, outflow=boundConditions_s$ID$)
    
    if using_obstacle_s$ID$:
        mantaMsg('Extrapolating object velocity')
        # ensure velocities inside of obs object, slightly add obvels outside of obs object
        # extrapolate with phiObsIn before joining (static) phiObsSIn grid to prevent flows into static obs
        extrapolateVec3Simple(vel=obvelC_s$ID$, phi=phiObsIn_s$ID$, distance=6, inside=True)
        extrapolateVec3Simple(vel=obvelC_s$ID$, phi=phiObsIn_s$ID$, distance=3, inside=False)
        resampleVec3ToMac(source=obvelC_s$ID$, target=obvel_s$ID$)
        
        mantaMsg('Initializing obstacle levelset')
        phiObsIn_s$ID$.join(phiObsSIn_s$ID$) # Join static obstacle map
        phiObsIn_s$ID$.floodFill(boundaryWidth=1)
        extrapolateLsSimple(phi=phiObsIn_s$ID$, distance=6, inside=True)
        extrapolateLsSimple(phi=phiObsIn_s$ID$, distance=3, inside=False)
        phiObs_s$ID$.join(phiObsIn_s$ID$)
        
        # Additional sanity check: fill holes in phiObs which can result after joining with phiObsIn
        phiObs_s$ID$.floodFill(boundaryWidth=1)
        extrapolateLsSimple(phi=phiObs_s$ID$, distance=6, inside=True)
        extrapolateLsSimple(phi=phiObs_s$ID$, distance=3, inside=False)
    
    mantaMsg('Initializing fluid levelset')
    phiIn_s$ID$.join(phiSIn_s$ID$) # Join static flow map
    extrapolateLsSimple(phi=phiIn_s$ID$, distance=6, inside=True)
    extrapolateLsSimple(phi=phiIn_s$ID$, distance=3, inside=False)
    
    if using_outflow_s$ID$:
        phiOutIn_s$ID$.join(phiOutSIn_s$ID$) # Join static outflow map
        phiOut_s$ID$.join(phiOutIn_s$ID$)
    
    setObstacleFlags(flags=flags_s$ID$, phiObs=phiObs_s$ID$, phiOut=phiOut_s$ID$, phiIn=phiIn_s$ID$, boundaryWidth=1)
    flags_s$ID$.fillGrid()
    
    # reset emission accumulation at the beginning of an adaptive frame
    if not s$ID$.timePerFrame:
        emission_s$ID$.setConst(0.)
    # accumulate emission value per adaptive step for later use in noise computation
    emission_s$ID$.join(emissionIn_s$ID$)
    
    applyEmission(flags=flags_s$ID$, target=density_s$ID$, source=densityIn_s$ID$, emissionTexture=emissionIn_s$ID$, type=FlagInflow|FlagOutflow)
    if using_heat_s$ID$:
        applyEmission(flags=flags_s$ID$, target=heat_s$ID$, source=heatIn_s$ID$, emissionTexture=emissionIn_s$ID$, type=FlagInflow|FlagOutflow)
    
    if using_colors_s$ID$:
        applyEmission(flags=flags_s$ID$, target=color_r_s$ID$, source=color_r_in_s$ID$, emissionTexture=emissionIn_s$ID$, type=FlagInflow|FlagOutflow)
        applyEmission(flags=flags_s$ID$, target=color_g_s$ID$, source=color_g_in_s$ID$, emissionTexture=emissionIn_s$ID$, type=FlagInflow|FlagOutflow)
        applyEmission(flags=flags_s$ID$, target=color_b_s$ID$, source=color_b_in_s$ID$, emissionTexture=emissionIn_s$ID$, type=FlagInflow|FlagOutflow)
    
    if using_fire_s$ID$:
        applyEmission(flags=flags_s$ID$, target=fuel_s$ID$, source=fuelIn_s$ID$, emissionTexture=emissionIn_s$ID$, type=FlagInflow|FlagOutflow)
        applyEmission(flags=flags_s$ID$, target=react_s$ID$, source=reactIn_s$ID$, emissionTexture=emissionIn_s$ID$, type=FlagInflow|FlagOutflow)
    
    mantaMsg('Smoke step / s$ID$.frame: ' + str(s$ID$.frame))
    if using_fire_s$ID$:
        process_burn_$ID$()
    smoke_step_$ID$()
    if using_fire_s$ID$:
        update_flame_$ID$()
    
    s$ID$.step()
    
    fluid_post_step_$ID$()
"#;

const SMOKE_ALLOC: &str = r#"
mantaMsg('Smoke alloc')
shadow_s$ID$     = s$ID$.create(RealGrid, name='$NAME_SHADOW$', sparse=False)
emission_s$ID$   = s$ID$.create(RealGrid, name='$NAME_EMISSION$', sparse=True)
emissionIn_s$ID$ = s$ID$.create(RealGrid, name='$NAME_EMISSIONIN$')
density_s$ID$    = s$ID$.create(RealGrid, name='$NAME_DENSITY$', sparse=True)
densityIn_s$ID$  = s$ID$.create(RealGrid, name='$NAME_DENSITYIN$', sparse=True)
heat_s$ID$       = None # allocated dynamically
heatIn_s$ID$     = None
flame_s$ID$      = None
fuel_s$ID$       = None
react_s$ID$      = None
fuelIn_s$ID$     = None
reactIn_s$ID$    = None
color_r_s$ID$    = None
color_g_s$ID$    = None
color_b_s$ID$    = None
color_r_in_s$ID$ = None
color_g_in_s$ID$ = None
color_b_in_s$ID$ = None

# Set some initial values
shadow_s$ID$.setConst(-1)

# Keep track of important objects in dict to load them later on
smoke_data_dict_final_s$ID$ = { 'density' : density_s$ID$, 'shadow' : shadow_s$ID$ }
smoke_data_dict_resume_s$ID$ = { 'densityIn' : densityIn_s$ID$, 'emission' : emission_s$ID$ }
"#;

const SMOKE_ALLOC_COLORS: &str = r#"
# Sanity check, clear grids first
if 'color_r_s$ID$' in globals(): del color_r_s$ID$
if 'color_g_s$ID$' in globals(): del color_g_s$ID$
if 'color_b_s$ID$' in globals(): del color_b_s$ID$

mantaMsg('Allocating colors')
color_r_s$ID$    = s$ID$.create(RealGrid, name='$NAME_COLORR$', sparse=True)
color_g_s$ID$    = s$ID$.create(RealGrid, name='$NAME_COLORG$', sparse=True)
color_b_s$ID$    = s$ID$.create(RealGrid, name='$NAME_COLORB$', sparse=True)
color_r_in_s$ID$ = s$ID$.create(RealGrid, name='$NAME_COLORRIN$', sparse=True)
color_g_in_s$ID$ = s$ID$.create(RealGrid, name='$NAME_COLORGIN$', sparse=True)
color_b_in_s$ID$ = s$ID$.create(RealGrid, name='$NAME_COLORBIN$', sparse=True)

# Add objects to dict to load them later on
if 'smoke_data_dict_final_s$ID$' in globals():
    smoke_data_dict_final_s$ID$.update(color_r=color_r_s$ID$, color_g=color_g_s$ID$, color_b=color_b_s$ID$)
if 'smoke_data_dict_resume_s$ID$' in globals():
    smoke_data_dict_resume_s$ID$.update(color_r_in=color_r_in_s$ID$, color_g_in=color_g_in_s$ID$, color_b_in=color_b_in_s$ID$)
"#;

const SMOKE_ALLOC_COLORS_NOISE: &str = r#"
# Sanity check, clear grids first
if 'color_r_sn$ID$' in globals(): del color_r_sn$ID$
if 'color_g_sn$ID$' in globals(): del color_g_sn$ID$
if 'color_b_sn$ID$' in globals(): del color_b_sn$ID$

mantaMsg('Allocating colors noise')
color_r_sn$ID$ = sn$ID$.create(RealGrid, name='$NAME_COLORR_NOISE$', sparse=True)
color_g_sn$ID$ = sn$ID$.create(RealGrid, name='$NAME_COLORG_NOISE$', sparse=True)
color_b_sn$ID$ = sn$ID$.create(RealGrid, name='$NAME_COLORB_NOISE$', sparse=True)

# Add objects to dict to load them later on
if 'smoke_noise_dict_final_s$ID$' in globals():
    smoke_noise_dict_final_s$ID$.update(color_r_noise=color_r_sn$ID$, color_g_noise=color_g_sn$ID$, color_b_noise=color_b_sn$ID$)
"#;

const SMOKE_ALLOC_FIRE: &str = r#"
# Sanity check, clear grids first
if 'flame_s$ID$' in globals(): del flame_s$ID$
if 'fuel_s$ID$' in globals(): del fuel_s$ID$
if 'react_s$ID$' in globals(): del react_s$ID$
if 'fuelIn_s$ID$' in globals(): del fuelIn_s$ID$
if 'reactIn_s$ID$' in globals(): del reactIn_s$ID$

mantaMsg('Allocating fire')
flame_s$ID$   = s$ID$.create(RealGrid, name='$NAME_FLAME$', sparse=True)
fuel_s$ID$    = s$ID$.create(RealGrid, name='$NAME_FUEL$', sparse=True)
react_s$ID$   = s$ID$.create(RealGrid, name='$NAME_REACT$', sparse=True)
fuelIn_s$ID$  = s$ID$.create(RealGrid, name='$NAME_FUELIN$', sparse=True)
reactIn_s$ID$ = s$ID$.create(RealGrid, name='$NAME_REACTIN$', sparse=True)

# Add objects to dict to load them later on
if 'smoke_data_dict_final_s$ID$' in globals():
    smoke_data_dict_final_s$ID$.update(flame=flame_s$ID$)
if 'smoke_data_dict_resume_s$ID$' in globals():
    smoke_data_dict_resume_s$ID$.update(fuel=fuel_s$ID$, react=react_s$ID$, fuelIn=fuelIn_s$ID$, reactIn=reactIn_s$ID$)
"#;

const SMOKE_ALLOC_FIRE_NOISE: &str = r#"
# Sanity check, clear grids first
if 'flame_sn$ID$' in globals(): del flame_sn$ID$
if 'fuel_sn$ID$' in globals(): del fuel_sn$ID$
if 'react_sn$ID$' in globals(): del react_sn$ID$

mantaMsg('Allocating fire noise')
flame_sn$ID$ = sn$ID$.create(RealGrid, name='$NAME_FLAME_NOISE$', sparse=True)
fuel_sn$ID$  = sn$ID$.create(RealGrid, name='$NAME_FUEL_NOISE$', sparse=True)
react_sn$ID$ = sn$ID$.create(RealGrid, name='$NAME_REACT_NOISE$', sparse=True)

# Add objects to dict to load them later on
if 'smoke_noise_dict_final_s$ID$' in globals():
    smoke_noise_dict_final_s$ID$.update(flame_noise=flame_sn$ID$)
if 'smoke_noise_dict_resume_s$ID$' in globals():
    smoke_noise_dict_resume_s$ID$.update(fuel_noise=fuel_sn$ID$, react_noise=react_sn$ID$)
"#;

const SMOKE_ALLOC_HEAT: &str = r#"
# Sanity check, clear grids first
if 'heat_s$ID$' in globals(): del heat_s$ID$
if 'heatIn_s$ID$' in globals(): del heatIn_s$ID$

mantaMsg('Allocating heat')
heat_s$ID$   = s$ID$.create(RealGrid, name='$NAME_TEMPERATURE$', sparse=True)
heatIn_s$ID$ = s$ID$.create(RealGrid, name='$NAME_TEMPERATUREIN$', sparse=True)

# Add objects to dict to load them later on
if 'smoke_data_dict_final_s$ID$' in globals():
    smoke_data_dict_final_s$ID$.update(heat=heat_s$ID$)
if 'smoke_data_dict_resume_s$ID$' in globals():
    smoke_data_dict_resume_s$ID$.update(heatIn=heatIn_s$ID$)
"#;

const SMOKE_ALLOC_NOISE: &str = r#"
mantaMsg('Smoke alloc noise')
vel_sn$ID$        = sn$ID$.create(MACGrid, name='$NAME_VELOCITY_NOISE$')
density_sn$ID$    = sn$ID$.create(RealGrid, name='$NAME_DENSITY_NOISE$', sparse=True)
phiIn_sn$ID$      = sn$ID$.create(LevelsetGrid, name='$NAME_PHIIN_NOISE$')
phiOut_sn$ID$     = sn$ID$.create(LevelsetGrid, name='$NAME_PHIOUT_NOISE$')
phiObs_sn$ID$     = sn$ID$.create(LevelsetGrid, name='$NAME_PHIOBS_NOISE$')
flags_sn$ID$      = sn$ID$.create(FlagGrid, name='$NAME_FLAGS_NOISE$')
tmpIn_sn$ID$      = sn$ID$.create(RealGrid, name='$NAME_TMPIN_NOISE$')
emissionIn_sn$ID$ = sn$ID$.create(RealGrid, name='$NAME_EMISSIONIN_NOISE$')
energy_s$ID$      = s$ID$.create(RealGrid, name='$NAME_ENERGY$')
tmpFlags_s$ID$    = s$ID$.create(FlagGrid, name='$NAME_TMPFLAGS$')
texture_u_s$ID$   = s$ID$.create(RealGrid, name='$NAME_TEXTURE_U$')
texture_v_s$ID$   = s$ID$.create(RealGrid, name='$NAME_TEXTURE_V$')
texture_w_s$ID$   = s$ID$.create(RealGrid, name='$NAME_TEXTURE_W$')
texture_u2_s$ID$  = s$ID$.create(RealGrid, name='$NAME_TEXTURE_U2$')
texture_v2_s$ID$  = s$ID$.create(RealGrid, name='$NAME_TEXTURE_V2$')
texture_w2_s$ID$  = s$ID$.create(RealGrid, name='$NAME_TEXTURE_W2$')
flame_sn$ID$      = None
fuel_sn$ID$       = None
react_sn$ID$      = None
color_r_sn$ID$    = None
color_g_sn$ID$    = None
color_b_sn$ID$    = None
wltnoise_sn$ID$   = sn$ID$.create(NoiseField, fixedSeed=265, loadFromFile=True)

mantaMsg('Initializing UV Grids')
uvGrid0_s$ID$ = s$ID$.create(VecGrid, name='$NAME_UV0$', sparse=False)
uvGrid1_s$ID$ = s$ID$.create(VecGrid, name='$NAME_UV1$', sparse=False)
resetUvGrid(target=uvGrid0_s$ID$, offset=uvs_offset_s$ID$)
resetUvGrid(target=uvGrid1_s$ID$, offset=uvs_offset_s$ID$)

# Sync UV and texture grids
copyVec3ToReal(source=uvGrid0_s$ID$, targetX=texture_u_s$ID$, targetY=texture_v_s$ID$, targetZ=texture_w_s$ID$)
copyVec3ToReal(source=uvGrid1_s$ID$, targetX=texture_u2_s$ID$, targetY=texture_v2_s$ID$, targetZ=texture_w2_s$ID$)

# Keep track of important objects in dict to load them later on
smoke_noise_dict_final_s$ID$ = { 'density_noise' : density_sn$ID$ }
smoke_noise_dict_resume_s$ID$ = { 'uv0_noise' : uvGrid0_s$ID$, 'uv1_noise' : uvGrid1_s$ID$ }
"#;

const SMOKE_LOAD_DATA: &str = r#"
def smoke_load_data_$ID$(path, framenr, file_format, resumable):
    mantaMsg('Smoke load data')
    dict = { **fluid_data_dict_final_s$ID$, **fluid_data_dict_resume_s$ID$, **smoke_data_dict_final_s$ID$, **smoke_data_dict_resume_s$ID$ } if resumable else { **fluid_data_dict_final_s$ID$, **smoke_data_dict_final_s$ID$ }
    fluid_file_import_s$ID$(dict=dict, path=path, framenr=framenr, file_format=file_format, file_name=file_data_s$ID$)
    
    copyVec3ToReal(source=vel_s$ID$, targetX=x_vel_s$ID$, targetY=y_vel_s$ID$, targetZ=z_vel_s$ID$)
"#;

const SMOKE_LOAD_NOISE: &str = r#"
def smoke_load_noise_$ID$(path, framenr, file_format, resumable):
    mantaMsg('Smoke load noise')
    dict = { **smoke_noise_dict_final_s$ID$, **smoke_noise_dict_resume_s$ID$ } if resumable else { **smoke_noise_dict_final_s$ID$ } 
    fluid_file_import_s$ID$(dict=dict, path=path, framenr=framenr, file_format=file_format, file_name=file_noise_s$ID$)
    
    if resumable:
        # Fill up xyz texture grids, important when resuming a bake
        copyVec3ToReal(source=uvGrid0_s$ID$, targetX=texture_u_s$ID$, targetY=texture_v_s$ID$, targetZ=texture_w_s$ID$)
        copyVec3ToReal(source=uvGrid1_s$ID$, targetX=texture_u2_s$ID$, targetY=texture_v2_s$ID$, targetZ=texture_w2_s$ID$)
"#;

const SMOKE_STANDALONE: &str = r#"
# Helper function to call cache load functions
def load_data(frame, cache_resumable):
    smoke_load_data_$ID$(os.path.join(cache_dir, 'data'), frame, file_format_data, cache_resumable)
    if using_noise_s$ID$:
        smoke_load_noise_$ID$(os.path.join(cache_dir, 'noise'), frame, file_format_data, cache_resumable)
    if using_guiding_s$ID$:
        fluid_load_guiding_$ID$(os.path.join(cache_dir, 'guiding'), frame, file_format_data)

# Helper function to call step functions
def step(frame):
    smoke_adaptive_step_$ID$(frame)
    if using_noise_s$ID$:
        smoke_step_noise_$ID$(frame)
"#;

const SMOKE_STEP: &str = r#"
def smoke_step_$ID$():
    mantaMsg('Smoke step low')
    
    # save original state for later (used during noise creation)
    velTmp_s$ID$.copyFrom(vel_s$ID$)
    
    if using_dissolve_s$ID$:
        mantaMsg('Dissolving smoke')
        dissolveSmoke(flags=flags_s$ID$, density=density_s$ID$, heat=heat_s$ID$, red=color_r_s$ID$, green=color_g_s$ID$, blue=color_b_s$ID$,                       speed=dissolveSpeed_s$ID$, logFalloff=using_logdissolve_s$ID$, dissolveScale=s$ID$.timestep / frameLengthUnscaled_s$ID$)
    
    mantaMsg('Advecting density')
    advectSemiLagrange(flags=flags_s$ID$, vel=vel_s$ID$, grid=density_s$ID$, order=2)
    
    if using_heat_s$ID$:
        mantaMsg('Advecting heat')
        advectSemiLagrange(flags=flags_s$ID$, vel=vel_s$ID$, grid=heat_s$ID$, order=2)
    
    if using_fire_s$ID$:
        mantaMsg('Advecting fire')
        advectSemiLagrange(flags=flags_s$ID$, vel=vel_s$ID$, grid=fuel_s$ID$, order=2)
        advectSemiLagrange(flags=flags_s$ID$, vel=vel_s$ID$, grid=react_s$ID$, order=2)
    
    if using_colors_s$ID$:
        mantaMsg('Advecting colors')
        advectSemiLagrange(flags=flags_s$ID$, vel=vel_s$ID$, grid=color_r_s$ID$, order=2)
        advectSemiLagrange(flags=flags_s$ID$, vel=vel_s$ID$, grid=color_g_s$ID$, order=2)
        advectSemiLagrange(flags=flags_s$ID$, vel=vel_s$ID$, grid=color_b_s$ID$, order=2)
    
    mantaMsg('Advecting velocity')
    advectSemiLagrange(flags=flags_s$ID$, vel=vel_s$ID$, grid=vel_s$ID$, order=2)
    
    if not domainClosed_s$ID$ or using_outflow_s$ID$:
        resetOutflow(flags=flags_s$ID$, real=density_s$ID$)
    
    mantaMsg('Vorticity')
    if using_fire_s$ID$:
        flame_s$ID$.copyFrom(fuel_s$ID$) # temporarily misuse flame grid as vorticity storage
        flame_s$ID$.multConst(flameVorticity_s$ID$ * s$ID$.timestep / frameLengthUnscaled_s$ID$)
    vorticityConfinement(vel=vel_s$ID$, flags=flags_s$ID$, strength=vorticity_s$ID$ * s$ID$.timestep / frameLengthUnscaled_s$ID$, strengthCell=flame_s$ID$ if using_fire_s$ID$ else None)
    
    if using_heat_s$ID$:
        mantaMsg('Adding heat buoyancy')
        addBuoyancy(flags=flags_s$ID$, density=heat_s$ID$, vel=vel_s$ID$, gravity=gravity_s$ID$, coefficient=buoyancy_heat_s$ID$, scale=False)
    mantaMsg('Adding buoyancy')
    addBuoyancy(flags=flags_s$ID$, density=density_s$ID$, vel=vel_s$ID$, gravity=gravity_s$ID$, coefficient=buoyancy_dens_s$ID$, scale=False)
    
    mantaMsg('Adding forces')
    addForceField(flags=flags_s$ID$, vel=vel_s$ID$, force=forces_s$ID$)
    
    # Cells inside obstacle should not contain any density, fire, etc.
    if deleteInObstacle_s$ID$:
        resetInObstacle(flags=flags_s$ID$, density=density_s$ID$, vel=vel_s$ID$, heat=heat_s$ID$, fuel=fuel_s$ID$, flame=flame_s$ID$, red=color_r_s$ID$, green=color_g_s$ID$, blue=color_b_s$ID$)
    
    # add initial velocity
    if using_invel_s$ID$:
        # Using cell centered invels, will be converted to MAC within the function
        setInitialVelocity(flags=flags_s$ID$, vel=vel_s$ID$, invel=invelC_s$ID$)
    
    mantaMsg('Walls')
    setWallBcs(flags=flags_s$ID$, vel=vel_s$ID$, obvel=obvel_s$ID$ if using_obstacle_s$ID$ else None)
    
    preconditioner_s$ID$ = PcMGDynamic if using_obstacle_s$ID$ and obvel_s$ID$.getMax() > 0 else PcMGStatic
    mantaMsg('Using preconditioner: ' + str(preconditioner_s$ID$))
    if using_guiding_s$ID$:
        mantaMsg('Guiding and pressure')
        PD_fluid_guiding(vel=vel_s$ID$, velT=velT_s$ID$, flags=flags_s$ID$, weight=weightGuide_s$ID$, blurRadius=beta_sg$ID$, pressure=pressure_s$ID$, tau=tau_sg$ID$, sigma=sigma_sg$ID$, theta=theta_sg$ID$, preconditioner=preconditioner_s$ID$, zeroPressureFixing=domainClosed_s$ID$)
    else:
        mantaMsg('Pressure')
        solvePressure(flags=flags_s$ID$, vel=vel_s$ID$, pressure=pressure_s$ID$, preconditioner=preconditioner_s$ID$, zeroPressureFixing=domainClosed_s$ID$) # closed domains require pressure fixing

def process_burn_$ID$():
    mantaMsg('Process burn')
    processBurn(fuel=fuel_s$ID$, density=density_s$ID$, react=react_s$ID$, red=color_r_s$ID$, green=color_g_s$ID$, blue=color_b_s$ID$, heat=heat_s$ID$, burningRate=burningRate_s$ID$, flameSmoke=flameSmoke_s$ID$, ignitionTemp=ignitionTemp_s$ID$, maxTemp=maxTemp_s$ID$, flameSmokeColor=flameSmokeColor_s$ID$)

def update_flame_$ID$():
    mantaMsg('Update flame')
    updateFlame(react=react_s$ID$, flame=flame_s$ID$)
"#;

const SMOKE_STEP_NOISE: &str = r#"
def smoke_step_noise_$ID$(framenr):
    mantaMsg('Manta step noise, frame ' + str(framenr))
    sn$ID$.frame = framenr
    
    copyRealToVec3(sourceX=texture_u_s$ID$, sourceY=texture_v_s$ID$, sourceZ=texture_w_s$ID$, target=uvGrid0_s$ID$)
    copyRealToVec3(sourceX=texture_u2_s$ID$, sourceY=texture_v2_s$ID$, sourceZ=texture_w2_s$ID$, target=uvGrid1_s$ID$)
    
    flags_sn$ID$.initDomain(boundaryWidth=0, phiWalls=phiObs_sn$ID$, outflow=boundConditions_s$ID$)
    
    mantaMsg('Interpolating grids')
    # Join big obstacle levelset after initDomain() call as it overwrites everything in phiObs
    if using_obstacle_s$ID$:
        phiIn_sn$ID$.copyFrom(phiObsIn_s$ID$) if upres_sn$ID$ <= 1 else interpolateGrid(target=phiIn_sn$ID$, source=phiObsIn_s$ID$) # mis-use phiIn_sn
        phiObs_sn$ID$.join(phiIn_sn$ID$)
    if using_outflow_s$ID$:
        phiOut_sn$ID$.copyFrom(phiOut_s$ID$) if upres_sn$ID$ <= 1 else interpolateGrid(target=phiOut_sn$ID$, source=phiOut_s$ID$)
    phiIn_sn$ID$.copyFrom(phiIn_s$ID$) if upres_sn$ID$ <= 1 else interpolateGrid(target=phiIn_sn$ID$, source=phiIn_s$ID$)
    vel_sn$ID$.copyFrom(velTmp_s$ID$) if upres_sn$ID$ <= 1 else interpolateMACGrid(target=vel_sn$ID$, source=velTmp_s$ID$)
    
    setObstacleFlags(flags=flags_sn$ID$, phiObs=phiObs_sn$ID$, phiOut=phiOut_sn$ID$, phiIn=phiIn_sn$ID$, boundaryWidth=1)
    flags_sn$ID$.fillGrid()
    
    # Interpolate emission grids and apply them to big noise grids
    tmpIn_sn$ID$.copyFrom(densityIn_s$ID$) if upres_sn$ID$ <= 1 else interpolateGrid(source=densityIn_s$ID$, target=tmpIn_sn$ID$)
    emissionIn_sn$ID$.copyFrom(emission_s$ID$) if upres_sn$ID$ <= 1 else interpolateGrid(source=emission_s$ID$, target=emissionIn_sn$ID$)
    
    # Higher-res noise grid needs scaled emission values
    tmpIn_sn$ID$.multConst(float(upres_sn$ID$))
    applyEmission(flags=flags_sn$ID$, target=density_sn$ID$, source=tmpIn_sn$ID$, emissionTexture=emissionIn_sn$ID$, type=FlagInflow|FlagOutflow)
    
    if using_colors_s$ID$:
        tmpIn_sn$ID$.copyFrom(color_r_in_s$ID$) if upres_sn$ID$ <= 1 else interpolateGrid(source=color_r_in_s$ID$, target=tmpIn_sn$ID$)
        applyEmission(flags=flags_sn$ID$, target=color_r_sn$ID$, source=tmpIn_sn$ID$, emissionTexture=emissionIn_sn$ID$, type=FlagInflow|FlagOutflow)
        tmpIn_sn$ID$.copyFrom(color_g_in_s$ID$) if upres_sn$ID$ <= 1 else interpolateGrid(source=color_g_in_s$ID$, target=tmpIn_sn$ID$)
        applyEmission(flags=flags_sn$ID$, target=color_g_sn$ID$, source=tmpIn_sn$ID$, emissionTexture=emissionIn_sn$ID$, type=FlagInflow|FlagOutflow)
        tmpIn_sn$ID$.copyFrom(color_b_in_s$ID$) if upres_sn$ID$ <= 1 else interpolateGrid(source=color_b_in_s$ID$, target=tmpIn_sn$ID$)
        applyEmission(flags=flags_sn$ID$, target=color_b_sn$ID$, source=tmpIn_sn$ID$, emissionTexture=emissionIn_sn$ID$, type=FlagInflow|FlagOutflow)
    
    if using_fire_s$ID$:
        tmpIn_sn$ID$.copyFrom(fuelIn_s$ID$) if upres_sn$ID$ <= 1 else interpolateGrid(source=fuelIn_s$ID$, target=tmpIn_sn$ID$)
        applyEmission(flags=flags_sn$ID$, target=fuel_sn$ID$, source=tmpIn_sn$ID$, emissionTexture=emissionIn_sn$ID$, type=FlagInflow|FlagOutflow)
        tmpIn_sn$ID$.copyFrom(reactIn_s$ID$) if upres_sn$ID$ <= 1 else interpolateGrid(source=reactIn_s$ID$, target=tmpIn_sn$ID$)
        applyEmission(flags=flags_sn$ID$, target=react_sn$ID$, source=tmpIn_sn$ID$, emissionTexture=emissionIn_sn$ID$, type=FlagInflow|FlagOutflow)
    
    mantaMsg('Noise step / sn$ID$.frame: ' + str(sn$ID$.frame))
    if using_fire_s$ID$:
        process_burn_noise_$ID$()
    step_noise_$ID$()
    if using_fire_s$ID$:
        update_flame_noise_$ID$()
    
    sn$ID$.step()
    
    copyVec3ToReal(source=uvGrid0_s$ID$, targetX=texture_u_s$ID$, targetY=texture_v_s$ID$, targetZ=texture_w_s$ID$)
    copyVec3ToReal(source=uvGrid1_s$ID$, targetX=texture_u2_s$ID$, targetY=texture_v2_s$ID$, targetZ=texture_w2_s$ID$)

def step_noise_$ID$():
    mantaMsg('Smoke step noise')
    
    if using_dissolve_s$ID$:
        mantaMsg('Dissolving noise')
        dissolveSmoke(flags=flags_sn$ID$, density=density_sn$ID$, heat=None, red=color_r_sn$ID$, green=color_g_sn$ID$, blue=color_b_sn$ID$,                       speed=dissolveSpeed_s$ID$, logFalloff=using_logdissolve_s$ID$, dissolveScale=s$ID$.timestep / frameLengthUnscaled_s$ID$)
    
    mantaMsg('Advecting UVs and updating UV weight')
    advectSemiLagrange(flags=flags_s$ID$, vel=vel_s$ID$, grid=uvGrid0_s$ID$, order=2)
    updateUvWeight(resetTime=sn$ID$.timestep*10.0 , index=0, numUvs=uvs_s$ID$, uv=uvGrid0_s$ID$, offset=uvs_offset_s$ID$)
    advectSemiLagrange(flags=flags_s$ID$, vel=vel_s$ID$, grid=uvGrid1_s$ID$, order=2)
    updateUvWeight(resetTime=sn$ID$.timestep*10.0 , index=1, numUvs=uvs_s$ID$, uv=uvGrid1_s$ID$, offset=uvs_offset_s$ID$)
    
    if not domainClosed_s$ID$ or using_outflow_s$ID$:
        resetOutflow(flags=flags_sn$ID$, real=density_sn$ID$)
    
    mantaMsg('Energy')
    computeEnergy(flags=flags_s$ID$, vel=vel_s$ID$, energy=energy_s$ID$)
    
    tmpFlags_s$ID$.copyFrom(flags_s$ID$)
    extrapolateSimpleFlags(flags=flags_s$ID$, val=tmpFlags_s$ID$, distance=2, flagFrom=FlagObstacle, flagTo=FlagFluid)
    extrapolateSimpleFlags(flags=tmpFlags_s$ID$, val=energy_s$ID$, distance=6, flagFrom=FlagFluid, flagTo=FlagObstacle)
    computeWaveletCoeffs(energy_s$ID$)
    
    sStr_s$ID$ = 1.0 * wltStrength_s$ID$
    sPos_s$ID$ = 2.0
    
    mantaMsg('Applying noise vec')
    for o in range(octaves_s$ID$):
        uvWeight_s$ID$ = getUvWeight(uvGrid0_s$ID$)
        applyNoiseVec3(flags=flags_sn$ID$, target=vel_sn$ID$, noise=wltnoise_sn$ID$, scale=sStr_s$ID$ * uvWeight_s$ID$, scaleSpatial=sPos_s$ID$ , weight=energy_s$ID$, uv=uvGrid0_s$ID$)
        uvWeight_s$ID$ = getUvWeight(uvGrid1_s$ID$)
        applyNoiseVec3(flags=flags_sn$ID$, target=vel_sn$ID$, noise=wltnoise_sn$ID$, scale=sStr_s$ID$ * uvWeight_s$ID$, scaleSpatial=sPos_s$ID$ , weight=energy_s$ID$, uv=uvGrid1_s$ID$)
        
        sStr_s$ID$ *= 0.06 # magic kolmogorov factor 
        sPos_s$ID$ *= 2.0 
    
    for substep in range(int(upres_sn$ID$)):
        if using_colors_s$ID$: 
            mantaMsg('Advecting colors noise')
            advectSemiLagrange(flags=flags_sn$ID$, vel=vel_sn$ID$, grid=color_r_sn$ID$, order=2)
            advectSemiLagrange(flags=flags_sn$ID$, vel=vel_sn$ID$, grid=color_g_sn$ID$, order=2)
            advectSemiLagrange(flags=flags_sn$ID$, vel=vel_sn$ID$, grid=color_b_sn$ID$, order=2)
        
        if using_fire_s$ID$: 
            mantaMsg('Advecting fire noise')
            advectSemiLagrange(flags=flags_sn$ID$, vel=vel_sn$ID$, grid=fuel_sn$ID$, order=2)
            advectSemiLagrange(flags=flags_sn$ID$, vel=vel_sn$ID$, grid=react_sn$ID$, order=2)
        
        mantaMsg('Advecting density noise')
        advectSemiLagrange(flags=flags_sn$ID$, vel=vel_sn$ID$, grid=density_sn$ID$, order=2)

def process_burn_noise_$ID$():
    mantaMsg('Process burn noise')
    processBurn(fuel=fuel_sn$ID$, density=density_sn$ID$, react=react_sn$ID$, red=color_r_sn$ID$, green=color_g_sn$ID$, blue=color_b_sn$ID$, burningRate=burningRate_s$ID$, flameSmoke=flameSmoke_s$ID$, ignitionTemp=ignitionTemp_s$ID$, maxTemp=maxTemp_s$ID$, flameSmokeColor=flameSmokeColor_s$ID$)

def update_flame_noise_$ID$():
    mantaMsg('Update flame noise')
    updateFlame(react=react_sn$ID$, flame=flame_sn$ID$)
"#;

const SMOKE_VARIABLES: &str = r#"
mantaMsg('Smoke variables low')
preconditioner_s$ID$    = PcMGStatic
using_colors_s$ID$      = $USING_COLORS$
using_heat_s$ID$        = $USING_HEAT$
using_fire_s$ID$        = $USING_FIRE$
using_noise_s$ID$       = $USING_NOISE$
vorticity_s$ID$         = $VORTICITY$
buoyancy_dens_s$ID$     = float($BUOYANCY_ALPHA$) / float($FLUID_DOMAIN_SIZE$)
buoyancy_heat_s$ID$     = float($BUOYANCY_BETA$) / float($FLUID_DOMAIN_SIZE$)
dissolveSpeed_s$ID$     = $DISSOLVE_SPEED$
using_logdissolve_s$ID$ = $USING_LOG_DISSOLVE$
using_dissolve_s$ID$    = $USING_DISSOLVE$
flameVorticity_s$ID$    = $FLAME_VORTICITY$
burningRate_s$ID$       = $BURNING_RATE$
flameSmoke_s$ID$        = $FLAME_SMOKE$
ignitionTemp_s$ID$      = $IGNITION_TEMP$
maxTemp_s$ID$           = $MAX_TEMP$
flameSmokeColor_s$ID$   = vec3($FLAME_SMOKE_COLOR_X$,$FLAME_SMOKE_COLOR_Y$,$FLAME_SMOKE_COLOR_Z$)
"#;

const SMOKE_VARIABLES_NOISE: &str = r#"
mantaMsg('Smoke variables noise')
wltStrength_s$ID$ = $WLT_STR$
uvs_s$ID$         = 2
uvs_offset_s$ID$  = vec3($MIN_RESX$, $MIN_RESY$, $MIN_RESZ$)
octaves_s$ID$     = int(math.log(upres_sn$ID$) / math.log(2.0) + 0.5) if (upres_sn$ID$ > 1) else 1
"#;

const SMOKE_WAVELET_NOISE: &str = r#"
# wavelet noise params
wltnoise_sn$ID$.posScale = vec3(int($BASE_RESX$), int($BASE_RESY$), int($BASE_RESZ$)) * (1. / $NOISE_POSSCALE$)
wltnoise_sn$ID$.timeAnim = $NOISE_TIMEANIM$
"#;

pub(super) const SMOKE: &[(&str, &[&str])] = &[
    ("", &[HEADER_LIBRARIES, MANTA_IMPORT]),
    ("", &[HEADER_VARIABLES, FLUID_VARIABLES, SMOKE_VARIABLES]),
    ("noise", &[FLUID_VARIABLES_NOISE, SMOKE_VARIABLES_NOISE]),
    ("guiding", &[FLUID_VARIABLES_GUIDING]),
    ("", &[HEADER_SOLVERS, FLUID_SOLVER]),
    ("noise", &[FLUID_SOLVER_NOISE]),
    ("guiding", &[FLUID_SOLVER_GUIDING]),
    ("", &[HEADER_GRIDS, FLUID_ALLOC, SMOKE_ALLOC]),
    ("noise", &[SMOKE_ALLOC_NOISE]),
    ("noise & colors", &[SMOKE_ALLOC_COLORS_NOISE]),
    ("noise & fire", &[SMOKE_ALLOC_FIRE_NOISE]),
    ("heat", &[SMOKE_ALLOC_HEAT]),
    ("colors", &[SMOKE_ALLOC_COLORS]),
    ("fire", &[SMOKE_ALLOC_FIRE]),
    ("guiding", &[FLUID_ALLOC_GUIDING]),
    ("obstacle", &[FLUID_ALLOC_OBSTACLE]),
    ("invel", &[FLUID_ALLOC_INVEL]),
    ("outflow", &[FLUID_ALLOC_OUTFLOW]),
    ("noise", &[SMOKE_WAVELET_NOISE]),
    ("", &[HEADER_TIME, FLUID_TIME_STEPPING, FLUID_ADAPT_TIME_STEP]),
    ("", &[HEADER_IMPORT, FLUID_FILE_IMPORT, FLUID_CACHE_HELPER, SMOKE_LOAD_DATA]),
    ("noise", &[SMOKE_LOAD_NOISE]),
    ("guiding", &[FLUID_LOAD_GUIDING]),
    ("", &[HEADER_PREPOST, FLUID_PRE_STEP, FLUID_POST_STEP]),
    ("", &[HEADER_STEPS, SMOKE_ADAPTIVE_STEP, SMOKE_STEP]),
    ("noise", &[SMOKE_STEP_NOISE]),
    ("", &[HEADER_MAIN, SMOKE_STANDALONE, FLUID_STANDALONE]),
];

pub(super) const LIQUID: &[(&str, &[&str])] = &[
    ("", &[HEADER_LIBRARIES, MANTA_IMPORT]),
    ("", &[HEADER_VARIABLES, FLUID_VARIABLES, LIQUID_VARIABLES]),
    ("mesh", &[FLUID_VARIABLES_MESH]),
    ("drops || bubble || floater || tracer", &[FLUID_VARIABLES_PARTICLES, LIQUID_VARIABLES_PARTICLES]),
    ("guiding", &[FLUID_VARIABLES_GUIDING]),
    ("viscosity", &[FLUID_VARIABLES_VISCOSITY]),
    ("", &[HEADER_SOLVERS, FLUID_SOLVER]),
    ("mesh", &[FLUID_SOLVER_MESH]),
    ("drops || bubble || floater || tracer", &[FLUID_SOLVER_PARTICLES]),
    ("guiding", &[FLUID_SOLVER_GUIDING]),
    ("viscosity", &[FLUID_SOLVER_VISCOSITY]),
    ("", &[HEADER_GRIDS, FLUID_ALLOC, LIQUID_ALLOC]),
    ("mesh", &[LIQUID_ALLOC_MESH]),
    ("drops || bubble || floater || tracer", &[LIQUID_ALLOC_PARTICLES]),
    ("guiding", &[FLUID_ALLOC_GUIDING]),
    ("obstacle", &[FLUID_ALLOC_OBSTACLE]),
    ("fractions", &[FLUID_ALLOC_FRACTIONS]),
    ("invel", &[FLUID_ALLOC_INVEL]),
    ("outflow", &[FLUID_ALLOC_OUTFLOW]),
    ("viscosity", &[LIQUID_ALLOC_VISCOSITY]),
    ("", &[HEADER_GRIDINIT, LIQUID_INIT_PHI]),
    ("", &[HEADER_TIME, FLUID_TIME_STEPPING, FLUID_ADAPT_TIME_STEP]),
    ("", &[HEADER_IMPORT, FLUID_FILE_IMPORT, FLUID_CACHE_HELPER, LIQUID_LOAD_DATA]),
    ("mesh", &[LIQUID_LOAD_MESH]),
    ("drops || bubble || floater || tracer", &[LIQUID_LOAD_PARTICLES]),
    ("guiding", &[FLUID_LOAD_GUIDING]),
    ("", &[HEADER_PREPOST, FLUID_PRE_STEP, FLUID_POST_STEP]),
    ("", &[HEADER_STEPS, LIQUID_ADAPTIVE_STEP, LIQUID_STEP]),
    ("mesh", &[LIQUID_STEP_MESH]),
    ("drops || bubble || floater || tracer", &[LIQUID_STEP_PARTICLES]),
    ("", &[HEADER_MAIN, LIQUID_STANDALONE, FLUID_STANDALONE]),
];

pub(super) fn stock_name(key: &str) -> Option<&'static str> {
    Some(match key {
        "NAME_COLORB" => "color_b",
        "NAME_COLORBIN" => "color_b_inflow",
        "NAME_COLORB_NOISE" => "color_b_noise",
        "NAME_COLORG" => "color_g",
        "NAME_COLORGIN" => "color_g_inflow",
        "NAME_COLORG_NOISE" => "color_g_noise",
        "NAME_COLORR" => "color_r",
        "NAME_COLORRIN" => "color_r_inflow",
        "NAME_COLORR_NOISE" => "color_r_noise",
        "NAME_DATA" => "fluid_data",
        "NAME_DENSITY" => "density",
        "NAME_DENSITYIN" => "density_inflow",
        "NAME_DENSITY_NOISE" => "density_noise",
        "NAME_EMISSION" => "emission",
        "NAME_EMISSIONIN" => "emissionIn",
        "NAME_EMISSIONIN_NOISE" => "emissionIn_noise",
        "NAME_ENERGY" => "energy",
        "NAME_FLAGS" => "flags",
        "NAME_FLAGS_MESH" => "flags_mesh",
        "NAME_FLAGS_NOISE" => "flags_noise",
        "NAME_FLAGS_PARTICLES" => "flags_secondary",
        "NAME_FLAME" => "flame",
        "NAME_FLAME_NOISE" => "flame_noise",
        "NAME_FORCES" => "forces",
        "NAME_FORCES_X" => "x_force",
        "NAME_FORCES_Y" => "y_force",
        "NAME_FORCES_Z" => "z_force",
        "NAME_FRACTIONS" => "fractions",
        "NAME_FUEL" => "fuel",
        "NAME_FUELIN" => "fuel_inflow",
        "NAME_FUEL_NOISE" => "fuel_noise",
        "NAME_GPI" => "gpi",
        "NAME_GPI_MESH" => "gpi_mesh",
        "NAME_GUIDEVELC" => "guidevelC",
        "NAME_GUIDEVEL_X" => "x_guidevel",
        "NAME_GUIDEVEL_Y" => "y_guidevel",
        "NAME_GUIDEVEL_Z" => "z_guidevel",
        "NAME_GUIDING" => "fluid_guiding",
        "NAME_INVELC" => "invelC",
        "NAME_INVEL_X" => "x_invel",
        "NAME_INVEL_Y" => "y_invel",
        "NAME_INVEL_Z" => "z_invel",
        "NAME_KINETICENERGY_PARTICLES" => "kinetic_energy_secondary",
        "NAME_MAPWEIGHTS" => "mapWeights",
        "NAME_MESH" => "fluid_mesh",
        "NAME_NEIGHBORRATIO_PARTICLES" => "neighbor_ratio_secondary",
        "NAME_NOISE" => "fluid_noise",
        "NAME_NORMAL_PARTICLES" => "normal_secondary",
        "NAME_NUMGUIDES" => "numGuides",
        "NAME_NUMOBS" => "numObs",
        "NAME_OBVEL" => "obvel",
        "NAME_OBVELC" => "obvelC",
        "NAME_OBVEL_X" => "x_obvel",
        "NAME_OBVEL_Y" => "y_obvel",
        "NAME_OBVEL_Z" => "z_obvel",
        "NAME_PARTICLES" => "fluid_particles",
        "NAME_PARTS" => "particles",
        "NAME_PARTSFORCE_PARTICLES" => "particles_force_secondary",
        "NAME_PARTSLIFE_PARTICLES" => "particles_life_secondary",
        "NAME_PARTSVELOCITY" => "particles_velocity",
        "NAME_PARTSVEL_PARTICLES" => "particles_velocity_secondary",
        "NAME_PARTS_PARTICLES" => "particles_secondary",
        "NAME_PHI" => "phi",
        "NAME_PHIGUIDEIN" => "phiGuideIn",
        "NAME_PHIIN" => "phi_inflow",
        "NAME_PHIIN_NOISE" => "phiIn_noise",
        "NAME_PHIOBS" => "phi_obstacle",
        "NAME_PHIOBSIN" => "phi_obstacle_inflow",
        "NAME_PHIOBSSIN" => "phiObsSIn",
        "NAME_PHIOBS_NOISE" => "phiObs_noise",
        "NAME_PHIOBS_PARTICLES" => "phiObs_secondary",
        "NAME_PHIOUT" => "phi_out",
        "NAME_PHIOUTIN" => "phi_out_inflow",
        "NAME_PHIOUTSIN" => "phiOutSIn",
        "NAME_PHIOUT_NOISE" => "phiOut_noise",
        "NAME_PHIOUT_PARTICLES" => "phiOut_secondary",
        "NAME_PHIPARTS" => "phi_particles",
        "NAME_PHIPARTS_MESH" => "phiParts_mesh",
        "NAME_PHISIN" => "phiSIn",
        "NAME_PHITMP" => "phi_previous",
        "NAME_PHI_MESH" => "phi_mesh",
        "NAME_PHI_PARTICLES" => "phi_secondary",
        "NAME_PINDEX" => "pindex",
        "NAME_PINDEX_MESH" => "pindex_mesh",
        "NAME_PP_MESH" => "pp_mesh",
        "NAME_PRESSURE" => "pressure",
        "NAME_REACT" => "react",
        "NAME_REACTIN" => "react_inflow",
        "NAME_REACT_NOISE" => "react_noise",
        "NAME_SHADOW" => "shadow",
        "NAME_TEMPERATURE" => "temperature",
        "NAME_TEMPERATUREIN" => "temperature_inflow",
        "NAME_TEXTURE_U" => "textureU",
        "NAME_TEXTURE_U2" => "textureU2",
        "NAME_TEXTURE_V" => "textureV",
        "NAME_TEXTURE_V2" => "textureV2",
        "NAME_TEXTURE_W" => "textureW",
        "NAME_TEXTURE_W2" => "textureW2",
        "NAME_TMPFLAGS" => "tmpFlags",
        "NAME_TMPIN_NOISE" => "tmpIn_noise",
        "NAME_TRAPPEDAIR_PARTICLES" => "trapped_air_secondary",
        "NAME_UV0" => "uv_grid_0",
        "NAME_UV1" => "uv_grid_1",
        "NAME_VELOCITY" => "velocity",
        "NAME_VELOCITYTMP" => "velocity_previous",
        "NAME_VELOCITYVEC_MESH" => "vertex_velocities_mesh",
        "NAME_VELOCITY_GUIDE" => "velocity_guide",
        "NAME_VELOCITY_MESH" => "velocity_mesh",
        "NAME_VELOCITY_NOISE" => "velocity_noise",
        "NAME_VELOCITY_PARTICLES" => "velocity_secondary",
        "NAME_VELOCITY_X" => "x_vel",
        "NAME_VELOCITY_Y" => "y_vel",
        "NAME_VELOCITY_Z" => "z_vel",
        "NAME_VELOLD" => "velOld",
        "NAME_VELPARTS" => "velParts",
        "NAME_VELT" => "velT",
        "NAME_WAVECREST_PARTICLES" => "wave_crest_secondary",
        "NAME_WEIGHTGUIDE" => "weightGuide",
        _ => return None,
    })
}
