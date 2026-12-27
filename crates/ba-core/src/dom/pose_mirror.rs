use super::{Result,ShimError};
use crate::dom::edit::{Edit,Key};
use ba_blend::{Value,rig::Bone};
use glam::{Mat4,Vec3,Vec4};
use std::collections::HashMap;

pub(super) struct ConstraintMirror<'a,'b> {
    pub world: Mat4,
    pub object: u64,
    pub bones: &'a HashMap<&'a str,&'a Bone>,
    pub channels: &'a HashMap<&'b str,Value<'b>>,
}

fn rest(bone:&Bone)->Mat4 {Mat4::from_cols_array_2d(&bone.rest)}
fn rotation(m:Mat4)->Mat4 {Mat4::from_cols(m.x_axis,m.y_axis,m.z_axis,Vec4::W)}
fn matrix(v:Value<'_>,field:&str)->Option<Mat4> {
    let m=Mat4::from_cols_array(&v.floats::<16>(field));
    (m.is_finite() && m.determinant().abs()>1e-20).then_some(m)
}

impl ConstraintMirror<'_, '_> {
    fn local(&self,channel:Option<Value<'_>>,owner:Value<'_>,space:i64,custom:Mat4)->Result<Mat4> {
        if matches!(space,1|6){return Ok(Mat4::IDENTITY);}
        let start=match space {
            0=>self.world.inverse(),
            2=>Mat4::IDENTITY,
            3=>channel.and_then(|ch|self.bones.get(ch.string("name"))).map_or(Mat4::IDENTITY,|b|rest(b)),
            5=>self.world.inverse()*custom,
            _=>return Ok(Mat4::IDENTITY),
        };
        let Some(ch)=channel else {
            let ob=owner.get(self.object);
            return Ok(match space {
                0|5=>if let Some(parent)=ob.and_then(|v|v.follow("parent")) {
                    let world=parent.file().object_world(parent.old()).map(|m|Mat4::from_cols_array_2d(&m)).unwrap_or(Mat4::IDENTITY);
                    (world*ob.and_then(|v|matrix(v,"parentinv")).unwrap_or(Mat4::IDENTITY)).inverse()
                        *if space==5{custom}else{Mat4::IDENTITY}
                }else{
                    let q=rotation(self.world);
                    let q=Mat4::from_cols(q.x_axis.normalize(),q.y_axis.normalize(),q.z_axis.normalize(),Vec4::W);
                    q.inverse()*if space==5{custom}else{Mat4::IDENTITY}
                },
                _=>Mat4::IDENTITY,
            });
        };
        let Some(bone)=self.bones.get(ch.string("name")) else {return Ok(start);};
        let parent=ch.follow("parent").and_then(|p|{
            let rest=rest(self.bones.get(p.string("name"))?);
            Some((matrix(p,"pose_mat").unwrap_or(rest),rest))
        });
        ba_anim::armature::convert_bone_space(bone,start,rest(bone),parent,true).map_err(|e|ShimError::value(e.to_string()))
    }

    fn custom(&self,constraint:Value<'_>)->Mat4 {
        if ![constraint.int("ownspace"),constraint.int("tarspace")].contains(&5){return Mat4::IDENTITY;}
        let Some(ob)=constraint.follow("space_object")else{return Mat4::IDENTITY;};
        let world=if ob.old()==self.object {self.world}else{
            ob.file().object_world(ob.old()).map(|m|Mat4::from_cols_array_2d(&m)).unwrap_or(Mat4::IDENTITY)
        };
        let name=constraint.string("space_subtarget");
        let pose=ob.follow("pose").and_then(|p|p.list("chanbase").find(|b|b.string("name")==name));
        world*pose.and_then(|p|matrix(p,"pose_mat")).unwrap_or(Mat4::IDENTITY)
    }

    pub(super) fn apply(&self,edit:&mut Edit<'_>, owner:Value<'_>,constraint:Value<'_>,data:Value<'_>,target:&str)->Result<()> {
        let key=Key::data(self.object,data.old());
        let axis=match data.ty() {
            "bTrackToConstraint"=>Some("reserved1"),
            "bLockTrackConstraint"|"bDampTrackConstraint"=>Some("trackflag"),
            "bShrinkwrapConstraint"=>Some("trackAxis"),
            _=>None,
        };
        if let Some(axis)=axis {
            let d=data.int(axis);
            if matches!(d,0|3){edit.int(key,axis,3-d)?;}
            return Ok(());
        }
        if data.ty()=="bKinematicConstraint" {
            let angle=(-std::f32::consts::PI-data.float("poleangle")+std::f32::consts::PI)
                .rem_euclid(std::f32::consts::TAU)-std::f32::consts::PI;
            return edit.floats(key,"poleangle",&[angle]);
        }
        let custom=self.custom(constraint);
        let target_mat=|| self.local(self.channels.get(target).copied(),owner,constraint.int("tarspace"),custom);
        let owner_mat=|| self.local(Some(owner),owner,constraint.int("ownspace"),custom);
        match data.ty() {
            "bActionConstraint"=> {
                let m=target_mat()?;
                let components=m.x_axis.truncate().abs().to_array();
                let mut axis=0;
                for i in 1..3{if components[i]>components[axis]{axis=i;}}
                let kind=data.int("type");
                let transform=if kind<10 && kind!=axis as i64 {Some(Mat4::from_scale(Vec3::NEG_ONE))}
                    else if kind==20+axis as i64 {Some(m.inverse()*Mat4::from_scale(Vec3::new(-1.,1.,1.))*m)}else{None};
                if let Some(transform)=transform {
                    for field in ["min","max"] {
                        let v=transform.transform_point3(Vec3::X*data.float(field)).x;
                        edit.floats(key,field,&[v])?;
                    }
                }
            }
            "bLocLimitConstraint"|"bRotLimitConstraint"=>{
                let rot=data.ty()=="bRotLimitConstraint";
                let m=if rot{rotation(owner_mat()?)}else{owner_mat()?};
                let inv=m.inverse();
                let fields=[["xmin","ymin","zmin"],["xmax","ymax","zmax"]];
                let [mut min,mut max]=fields.map(|fields|m.transform_point3(Vec3::from(fields.map(|v|data.float(v)))));
                for i in if rot{1..3}else{0..1} {(min[i],max[i])=(-max[i],-min[i]);}
                for (fields,v) in fields.into_iter().zip([min,max]){
                    for (field,v) in fields.into_iter().zip(inv.transform_point3(v).to_array()){edit.floats(key,field,&[v])?;}
                }
                if !rot {
                    let flag=data.int("flag");
                    if matches!(flag&3,1|2){edit.int(key,"flag",flag^3)?;}
                }
            }
            "bTransformConstraint"=>mirror_transform(edit,key,data,owner_mat()?,target_mat()?)?,
            _=>{}
        }
        Ok(())
    }
}

fn mirror_transform(edit:&mut Edit<'_>,key:Key,data:Value<'_>,owner:Mat4,target:Mat4)->Result<()> {
    let read=|m:Mat4,fields:[&str;2]|fields.map(|f|m.transform_point3(data.floats::<3>(f).into()));
    let mut write=|inv:Mat4,fields:[&str;2],values:[Vec3;2]|->Result<()> {
        for (field,v) in fields.into_iter().zip(values) {edit.floats(key,field,&inv.transform_point3(v).to_array())?;}
        Ok(())
    };
    let owner_rot=rotation(owner);
    let target_rot=rotation(target);
    for (fields,m,axes) in [(["from_min","from_max"],owner,0..1),(["from_min_rot","from_max_rot"],owner_rot,1..3)] {
        let [mut min,mut max]=read(m,fields);
        for i in axes{(min[i],max[i])=(-max[i],-min[i]);}
        write(m.inverse(),fields,[min,max])?;
    }
    let from=data.int("from");
    let to=data.int("to");
    let axis=data.field("map").and_then(|v|v.bytes().get(..3)?.try_into().ok()).unwrap_or([0;3]);
    for (kind,fields,m) in [(0,["to_min","to_max"],target),(1,["to_min_rot","to_max_rot"],target_rot),
                              (2,["to_min_scale","to_max_scale"],target)] {
        let [mut min,mut max]=read(m,fields);
        if kind==to {
            if kind==0{min[0]*=-1.;max[0]*=-1.;}
            if kind==1{
                min[2]*=-1.;max[2]*=-1.;
                if (from==0&&axis[1]!=0)||(from==1&&axis[1]!=1)||from==2 {min[1]*=-1.;max[1]*=-1.;}
            }
            for i in 0..3 {
                if kind==1 && from==1 && axis[i]==1 && i==1 {(min[i],max[i])=(-max[i],-min[i]);}
                else if if kind==1 {(from==0&&axis[i]==0&&i!=1)||(from==1&&(axis[i]==2||axis[i]==1&&i!=1))}
                    else {(from==0&&axis[i]==0)||(from==1&&axis[i]!=0)} {std::mem::swap(&mut min[i],&mut max[i]);}
            }
        }
        write(m.inverse(),fields,[min,max])?;
    }
    Ok(())
}
