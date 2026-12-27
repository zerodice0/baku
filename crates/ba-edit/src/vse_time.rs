use serde::{Deserialize,Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Key {
    pub frame:f64,
    pub factor:f64,
    pub flags:i64,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Timing {
    pub start:f64,
    pub length:f64,
    pub playback_length:f64,
    pub rate:f64,
    pub trim:f64,
    pub strobe:f64,
    pub reverse:bool,
}

impl Timing {
    pub fn frame(self,timeline:f64,retime:impl FnOnce(f64)->Option<f64>)->f64 {
        let delta=if self.reverse {self.start+self.playback_length-1.-timeline}else{timeline-self.start};
        let index=delta.max(0.)*self.rate;
        let mut source=retime(index).map_or(index,|f|f*self.length).clamp(0.,self.length-1.);
        if self.strobe>1.{source-=source%self.strobe;}
        source+self.trim
    }

}

pub fn sample(keys:&[Key],length:f64,frame:f64)->Option<f64> {
    if keys.len()<2{return None;}
    let right=keys.partition_point(|k|k.frame<=frame).clamp(1,keys.len()-1);
    let [a,b]=[keys[right-1],keys[right]];
    Some(segment(right.checked_sub(2).map(|i|keys[i]),a,b,keys.get(right+1).copied(),length,frame))
}

pub fn segment(previous:Option<Key>,start:Key,end:Key,next:Option<Key>,length:f64,frame:f64)->f64 {
    let [x,y,r,v]=[start.frame,start.factor,end.frame,end.factor];
    let step=(v-y)/(r-x).max(f64::EPSILON);
    let linear=y+step*(frame-x).max(0.);
    if start.flags&1!=0 && let Some(previous)=previous && let Some(next)=next {
        let left=(y-previous.factor)/(x-previous.frame).max(f64::EPSILON);
        let right=(next.factor-v)/(next.frame-r).max(f64::EPSILON);
        if (left-right).abs()*length<0.01{return (y+left*(frame-x)).min(1.);}
        // The exact transition is the circular arc tangent to the neighboring segments.
        let dy=(r-x+right*(v-y))/(right-left);
        let cx=x-left*dy;
        let cy=y+dy;
        let rad2=(x-cx).mul_add(x-cx,(y-cy)*(y-cy));
        let h2=rad2-(frame-cx)*(frame-cx);
        if h2.is_finite() && h2>=0. {return (cy+h2.sqrt().copysign(y-cy)).min(1.);}
    }
    linear.min(1.)
}

#[cfg(test)]
mod tests {
    use super::{Key,sample};

    #[test]
    fn rounded_speed_transition_uses_the_tangent_circle() {
        // The transition has center (1, 1) and radius 1. Its right end
        // is (1.6, 0.2), where the tangent has slope 0.75.
        let key=|frame,factor,flags|Key{frame,factor,flags};
        let keys=[key(0.,0.,0),key(1.,0.,1),key(1.6,0.2,2),key(2.4,0.8,0)];
        let actual=sample(&keys,10.,1.3).unwrap();
        assert!((actual-(1.-0.91_f64.sqrt())).abs()<1e-12);
        // Blender uses the last segment when a request runs past the last key.
        assert!((sample(&keys,10.,2.6).unwrap()-0.95).abs()<1e-12);
    }
}
