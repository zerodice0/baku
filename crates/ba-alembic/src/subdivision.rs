use super::{Archive, Error, Property, Result, find, required, validate_counts};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Subdivision {
    /// Sharpness is in Alembic/OpenSubdiv units (0 through 10), not Blender's crease weight.
    pub edges: Vec<([u32; 2], f32)>,
    pub corners: Vec<(u32, f32)>,
    pub holes: Vec<u32>,
    pub boundary: Option<i32>,
    pub face_varying_boundary: Option<i32>,
    pub propagate_corners: Option<i32>,
    pub levels: Option<[i32; 2]>,
}

impl<'a> Archive<'a> {
    pub(super) fn subdivision(
        &self,
        props: &[Property<'a>],
        time: f64,
        points: usize,
        faces: usize,
    ) -> Result<(Subdivision, bool)> {
        let int = |props: &[Property<'a>], key: &str| {
            find(props, key)
                .map(|p| {
                    let data = self.discrete(p, time)?;
                    Ok::<_, Error>(i32::from_le_bytes(
                        data.try_into()
                            .map_err(|_| Error::Invalid("invalid SubD control"))?,
                    ))
                })
                .transpose()
        };
        let mut s = Subdivision {
            boundary: int(props, ".interpolateBoundary")?,
            face_varying_boundary: int(props, ".faceVaryingInterpolateBoundary")?,
            propagate_corners: int(props, ".faceVaryingPropagateCorners")?,
            ..Default::default()
        };
        if let Some(user) = find(props, ".userProperties") {
            let p = self.compound(user)?;
            if let (Some(a), Some(b)) = (
                int(&p, "subdivViewportLevels")?,
                int(&p, "subdivRenderLevels")?,
            ) {
                s.levels = Some([a, b]);
            }
        }
        if let Some(indices) = find(props, ".creaseIndices") {
            let ii = self.uints(indices, time)?;
            let ll = self.uints(required(props, ".creaseLengths")?, time)?;
            let ss = self.float_values(required(props, ".creaseSharpnesses")?, time)?;
            validate_counts(&ll, ii.len(), 2)?;
            let per_chain = ss.len() == ll.len();
            if ii.iter().any(|&i| i as usize >= points)
                || !per_chain && ss.len() != ii.len() - ll.len()
            {
                return Err(Error::Invalid("invalid SubD edge creases"));
            }
            let mut offset = 0;
            let mut edge = 0;
            for (j, count) in ll.into_iter().enumerate() {
                let end = offset + count as usize;
                for e in ii[offset..end].windows(2) {
                    let sharp = ss[if per_chain { j } else { edge }];
                    s.edges.push(([e[0], e[1]], sharp));
                    edge += 1;
                }
                offset = end;
            }
        }
        if let Some(indices) = find(props, ".cornerIndices") {
            let ii = self.uints(indices, time)?;
            let ss = self.float_values(required(props, ".cornerSharpnesses")?, time)?;
            if ii.len() != ss.len() || ii.iter().any(|&i| i as usize >= points) {
                return Err(Error::Invalid("invalid SubD corner creases"));
            }
            s.corners = ii.into_iter().zip(ss).collect();
        }
        if let Some(holes) = find(props, ".holes") {
            s.holes = self.uints(holes, time)?;
            if s.holes.iter().any(|&f| f as usize >= faces) {
                return Err(Error::Invalid("invalid SubD hole face index"));
            }
        }
        let animated = props.iter().any(|p| {
            p.is_animated()
                && matches!(
                    p.name,
                    ".creaseIndices"
                        | ".creaseLengths"
                        | ".creaseSharpnesses"
                        | ".cornerIndices"
                        | ".cornerSharpnesses"
                        | ".holes"
                )
        });
        Ok((s, animated))
    }
}
