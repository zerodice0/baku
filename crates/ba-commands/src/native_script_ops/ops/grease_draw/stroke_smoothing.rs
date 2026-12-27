use super::*;
use super::stroke::Sample;
use ba_blend::grease_pencil as gp;
use glam::Vec2;

#[derive(Default)]
pub(super) struct Smoothing {
    start:usize,
    orig:Vec<[f32;2]>,
    sums:Vec<(Vec2,usize)>,
    blurred:Vec<[f32;2]>,
    path:Vec<(Vec2,f32)>,
}

impl Smoothing {
    pub(super) fn update(&mut self,samples:&mut [Sample],previous_end:usize,strength:f32)->Rna<()> {
        if strength<=0.{return Ok(());}
        self.orig.extend(samples[previous_end..].iter().map(|p|p.mouse.to_array()));
        self.sums.extend(samples[previous_end..].iter().map(|p|(p.mouse,1)));
        let src=&self.orig[self.start..];
        if src.len()<8{return Ok(());}
        self.blurred.clear();
        let coord=|i|Vec2::from_array(src[i]);
        for i in 0..src.len(){
            let p=coord(i);
            let mut shift=Vec2::ZERO;
            let mut sum=0.;
            for (j,w) in gp::smooth_weights(3,src.len() as isize,i as isize,false,true,true){
                shift+=(coord(j)-p)*w as f32;
                sum+=w as f32;
            }
            self.blurred.push((p+shift*(strength/sum)).to_array());
        }
        let fit=NativeEngine::gp_fit_screen_stroke(src,&self.blurred,5.*strength)?;
        self.path.clear();
        if fit.len()==1 {
            self.path.push((Vec2::from_array(fit[0][1]),0.));
        }
        for handles in fit.windows(2){
            let [a,b,c,d]=[handles[0][1],handles[0][2],handles[1][0],handles[1][1]].map(Vec2::from_array);
            for n in 0..32 {
                let t=n as f32/32.;
                let p=a.lerp(b,t).lerp(b.lerp(c,t),t).lerp(b.lerp(c,t).lerp(c.lerp(d,t),t),t);
                let length=self.path.last().map_or(0.,|&(q,len)|len+p.distance(q));
                self.path.push((p,length));
            }
        }
        let mut converged=0;
        let mut length=0.;
        let mut index=0;
        for (i,sample) in samples[self.start..].iter_mut().enumerate(){
            let p=if i+1==src.len(){coord(i)}else{
                length+=coord(i).distance(coord(i+1));
                while index+1<self.path.len() && self.path[index+1].1<=length{index+=1;}
                let (a,s)=self.path[index];
                self.path.get(index+1).map_or(a,|&(b,u)|a.lerp(b,(length-s)/(u-s)))
            };
            let (sum,count)=&mut self.sums[self.start+i];
            *sum+=p;*count+=1;
            let fitted=*sum/ *count as f32;
            if converged==i && fitted.distance(sample.mouse)<0.1 {converged+=1;}
            sample.mouse=fitted;
        }
        self.start+=converged;
        Ok(())
    }
}
