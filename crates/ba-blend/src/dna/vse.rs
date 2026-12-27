//! Blender's sequencer uses modern RNA type names but writes legacy SDNA ones.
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
