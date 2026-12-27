const __STORM_ADDON = {
    __name__: "hydra_storm", __file__: "hydra_storm/__init__.py",
    bl_info: {
        name: "Hydra Storm render engine", author: "Blender Foundation, AMD", version: [1, 0, 0],
        description: "USD's high performance rasterizing renderer", category: "Render", support: "OFFICIAL",
        warning: "", location: "", tracker_url: "", doc_url: "", show_expanded: false,
    },
};
const __STORM_EXCLUDED = new Set([
    "RENDER_PT_stamp", "DATA_PT_light", "DATA_PT_spot", "NODE_DATA_PT_light", "DATA_PT_falloff_curve",
    "RENDER_PT_post_processing", "RENDER_PT_simplify", "SCENE_PT_audio", "RENDER_PT_freestyle",
]);
const __STORM_EEVEE = new Set([
    "MATERIAL_PT_preview", "EEVEE_MATERIAL_PT_context_material", "EEVEE_MATERIAL_PT_surface",
    "EEVEE_MATERIAL_PT_volume", "EEVEE_MATERIAL_PT_settings", "EEVEE_WORLD_PT_surface",
]);

function __stormPanels() {
    const module = "hydra_storm.ui";
    const render = "STORM_HYDRA_RENDER_PT_";
    const rows = [];
    const panel = (id, label, context, parent, closed, draw, withLight = false) => {
        __def(module + ":" + id, () => {
            __ns(module)[id] = __class(id, module, [__TYPES.Panel], d => {
                d.bl_label = label;
                d.bl_space_type = "PROPERTIES";
                d.bl_region_type = "WINDOW";
                d.bl_context = context;
                d.COMPAT_ENGINES = new Set(["HYDRA_STORM"]);
                if (parent) d.bl_parent_id = parent;
                if (closed) d.bl_options = new Set(["DEFAULT_CLOSED"]);
                d.poll = __classmethod((_, c) => c.engine === "HYDRA_STORM" && (!withLight || __t(c.light)));
                d.draw = draw;
            });
        });
        rows.push(["P", id, module, "PROPERTIES", "WINDOW", parent, context, "", 0]);
    };
    const split = layout => { layout.use_property_split = true; layout.use_property_decorate = false; return layout; };
    panel(render + "quality", "Quality", "render", "", false, () => {});
    panel(render + "volumes", "Volumes", "render", "", true, () => {});
    for (const [suffix, label, mode] of [["viewport", "Viewport", "viewport"], ["render", "Render", "final"]]) {
        panel(render + "quality_" + suffix, label, "render", render + "quality", false, (self, context) => {
            const layout = split(self.layout), settings = context.scene.hydra_storm[mode];
            layout.prop(settings, "max_lights");
            layout.prop(settings, "use_tiny_prim_culling");
        });
        panel(render + "volumes_" + suffix, label, "render", render + "volumes", false, (self, context) => {
            const layout = split(self.layout).column(__kw({align: true})), settings = context.scene.hydra_storm[mode];
            layout.prop(settings, "volume_raymarching_step_size", __kw({text: "Step Size"}));
            layout.prop(settings, "volume_raymarching_step_size_lighting", __kw({text: "Step Size Lightning"}));
            layout.prop(settings, "volume_max_texture_memory_per_field");
        });
    }
    panel(render + "film", "Film", "render", "", true, (self, c) => {
        split(self.layout).prop(c.scene.render, "film_transparent", __kw({text: "Transparent Background"}));
    });
    panel(render + "passes", "Passes", "view_layer", "", false, () => {});
    panel(render + "passes_data", "Data", "view_layer", render + "passes", false, (self, c) => {
        const col = split(self.layout).column(__kw({heading: "Include", align: true}));
        col.prop(c.view_layer, "use_pass_combined");
        col.prop(c.view_layer, "use_pass_z");
    });
    panel("STORM_HYDRA_LIGHT_PT_light", "Light", "data", "", false, (self, c) => {
        const l = c.light, layout = self.layout;
        layout.prop(l, "type", __kw({expand: true}));
        split(layout);
        let col = layout.column();
        const row = col.column(__kw({align: true, heading: "Temperature"})).column(__kw({align: true})).row(__kw({align: true}));
        row.prop(l, "use_temperature", __kw({text: ""}));
        const sub = row.row();
        sub.active = l.use_temperature;
        sub.prop(l, "temperature", __kw({text: ""}));
        col.prop(l, "color", __kw({text: l.use_temperature ? "Tint" : "Color"}));
        col = layout.column();
        for (const key of ["energy", "exposure", "normalize"]) col.prop(l, key);
        col.separator();
        if (l.type === "POINT") col.row(__kw({align: true})).prop(l, "shadow_soft_size", __kw({text: "Radius"}));
        if (l.type === "SPOT") {
            const spot = col.column(__kw({align: true}));
            spot.prop(l, "spot_size", __kw({text: "Angle", slider: true}));
            spot.prop(l, "spot_blend", __kw({slider: true}));
            col.prop(l, "show_cone");
        }
        if (l.type === "SUN") col.prop(l, "angle");
        if (l.type === "AREA") {
            col.prop(l, "shape", __kw({text: "Shape"}));
            const dims = col.column(__kw({align: true}));
            if (l.shape === "RECTANGLE" || l.shape === "ELLIPSE") {
                dims.prop(l, "size", __kw({text: "Size X"}));
                dims.prop(l, "size_y", __kw({text: "Y"}));
            } else dims.prop(l, "size");
        }
    }, true);
    __def(module + ":classes", () => { __ns(module).classes = rows.map(r => __ns(module)[r[1]]); });
    __classIndex(rows);
}
__stormPanels();
