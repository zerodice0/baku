use super::Op;

pub(super) const OPS: &[Op] = &[
    Op {
        id: "node.add_zone",
        keys: &[
            "input_node_type",
            "output_node_type",
            "add_default_geometry_link",
            "offset",
            "settings",
            "use_transform",
        ],
        poll: super::node_edit::editable,
        run: super::node_edit::zone::<4>,
    },
    Op {
        id: "node.simulation_zone_item_add",
        keys: &["node_identifier", "show_dialog", "init_from_active", "socket_type", "item_name"],
        poll: super::node_edit::editable,
        run: super::node_edit::edit_item::<15, 1>,
    },
    Op {
        id: "node.simulation_zone_item_remove",
        keys: &["node_identifier"],
        poll: super::node_edit::editable,
        run: super::node_edit::edit_item::<15, 0>,
    },
];


