//! Blender's sequencer uses modern RNA names but writes legacy SDNA names.
//! The aliases below match `makesdna/intern/dna_rename_defs.h`; never rewrite DNA1.
use super::Dna;

impl Dna {
    /// The actual SDNA spelling of a sequencer record type used by RNA.
    pub fn vse_disk_type<'a>(&self, rna: &'a str) -> &'a str {
        if self.find("Sequence").is_none() {
            return rna;
        }
        match rna {
            "Strip" => "Sequence",
            "StripData" => "Strip",
            "StripConnection" => "SeqConnection",
            "SeqRetimingKey" => "SeqRetimingHandle",
            "StripModifierData" => "SequenceModifierData",
            "TransformVarsLegacy" => "TransformVars",
            _ => rna,
        }
    }

    /// Classify a sequencer record without changing its serialized name or index.
    pub fn vse_rna_type<'a>(&self, disk: &'a str) -> &'a str {
        match disk {
            "Sequence" => "Strip",
            "Strip" if self.find("Sequence").is_some() => "StripData",
            "SeqConnection" => "StripConnection",
            "SeqRetimingHandle" => "SeqRetimingKey",
            "SequenceModifierData" => "StripModifierData",
            "TransformVars" => "TransformVarsLegacy",
            _ => disk,
        }
    }
}

pub(super) fn member(ty: &str, name: &str) -> Option<&'static str> {
    Some(match (ty, name) {
        ("Editing", "act_strip") => "act_seq",
        ("MetaStack", "parent_strip") => "parseq",
        ("Sequence", "channel") => "machine",
        ("Sequence", "data") => "strip",
        ("Sequence", "input1") => "seq1",
        ("Sequence", "input2") => "seq2",
        ("Sequence", "retiming_keys") => "retiming_handles",
        ("Sequence", "retiming_keys_num") => "retiming_handle_num",
        ("Strip", "color_balance_legacy") => "color_balance",
        ("Strip" | "StripProxy", "dirpath") => "dir",
        ("StripProxy", "filename") => "file",
        ("StripElem", "filename") => "name",
        ("SeqConnection", "strip_ref") => "seq_ref",
        ("SequenceModifierData", "mask_strip") => "mask_sequence",
        ("TextVars", "text_legacy") => "text",
        ("bSound", "filepath") => "name",
        _ => return None,
    })
}
