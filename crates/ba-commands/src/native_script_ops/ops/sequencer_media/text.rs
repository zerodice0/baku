use super::*;

struct Text<'a>{h:Handle,text:&'a str,cursor:usize,anchor:[usize;2],len:usize}
fn get<'a>(e:&'a NativeEngine,t:&Targets)->Rna<Text<'a>>{
    let h=active(e,t)?.ok_or_else(||ShimError::missing("active text strip"))?;
    let v=e.value(h)?.follow("effectdata").ok_or_else(||ShimError::missing("text data"))?;
    let text=v.string("text_ptr");
    let len=text.chars().count();
    let at=|k| (v.int(k).max(0) as usize).min(len);
    Ok(Text{h,text,cursor:at("cursor_offset"),anchor:[at("selection_start_offset"),at("selection_end_offset")],len})
}
impl Text<'_>{
    fn span(&self)->[usize;2]{[self.anchor[0].min(self.anchor[1]),self.anchor[0].max(self.anchor[1])]}
    fn byte(&self,at:usize)->usize{self.text.char_indices().nth(at).map_or(self.text.len(),|(i,_)|i)}
    fn replacement(&self,[x,y]:[usize;2],replacement:&str)->String{
        let [a,b]=[self.byte(x),self.byte(y)];
        let mut out=String::with_capacity(self.text.len()-(b-a)+replacement.len());
        out.push_str(&self.text[..a]);out.push_str(replacement);out.push_str(&self.text[b..]);out
    }
}
fn change(e:&mut NativeEngine,t:&Targets,insert:&str)->Rna<&'static str>{
    let text=get(e,t)?;
    let h=text.h;
    let [mut a, mut b]=text.span();
    if a==b{a=text.cursor;b=a;}
    let out=text.replacement([a,b],insert);
    e.vse_text_state(h,Some(&out),a+insert.chars().count(),[0,0])?;
    Ok(FINISHED)
}
pub(super) fn toggle(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=get(e,t)?.h;
    let flag=e.value(h)?.int("flag")^64;
    e.vse_strip_flag_updates(&[(h,flag)])?;
    Ok(FINISHED)
}
pub(super) fn deselect(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,w:&mut Vec<String>)->Rna<&'static str>{
    let text=get(e,t)?;
    if text.anchor[0]==text.anchor[1]{return toggle(e,&Map::new(),t,w);}
    e.vse_text_state(text.h,None,text.cursor,[0,0])?;
    Ok(FINISHED)
}
pub(super) fn select_all(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let text=get(e,t)?;
    e.vse_text_state(text.h,None,text.cursor,[0,text.len])?;
    Ok(FINISHED)
}
pub(super) fn insert<const LINE:bool>(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let value=if LINE{"\n"}else{operator_string(p,"string","")?};
    if value.is_empty(){return Ok("CANCELLED|PASS_THROUGH");}
    change(e,t,value)
}
pub(super) fn copy<const CUT:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let text=get(e,t)?;
    let [a,b]=text.span();
    if a==b{return Ok(CANCELLED);}
    let clip=text.text[text.byte(a)..text.byte(b)].to_owned();
    e.vse_text_clipboard_set(&clip);
    if CUT{change(e,t,"")?;}
    Ok(FINISHED)
}
pub(super) fn paste(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(clip)=e.vse_text_clipboard_get().filter(|v|!v.is_empty())else{return Ok(CANCELLED);};
    change(e,t,&clip)
}
pub(super) fn delete(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let kind=choice(p,"type","NEXT_OR_SELECTION",&["NEXT_OR_SELECTION","PREVIOUS_OR_SELECTION"])?;
    let text=get(e,t)?;let h=text.h;
    let [a,b]=text.span();
    let span=if a!=b{[a,b]}else if kind=="NEXT_OR_SELECTION"&&text.cursor<text.len{[text.cursor,text.cursor+1]}
        else if kind=="PREVIOUS_OR_SELECTION"&&text.cursor>0{[text.cursor-1,text.cursor]}else{return Ok(CANCELLED);};
    let out=text.replacement(span,"");
    e.vse_text_state(h,Some(&out),span[0],[0,0])?;
    Ok(FINISHED)
}
pub(super) fn move_cursor(run:&mut Run<'_>,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    use crate::handlers::render::vse::text::{CursorLine, move_cursor_line};

    let e = &mut *run.engine;
    let ty=choice(p,"type","LINE_BEGIN",&["LINE_BEGIN","LINE_END","TEXT_BEGIN","TEXT_END","PREVIOUS_CHARACTER","NEXT_CHARACTER","PREVIOUS_WORD","NEXT_WORD","PREVIOUS_LINE","NEXT_LINE"])?;
    let select=operator_bool(p,"select_text",false)?;
    let text=get(e,t)?;
    let at=text.cursor;
    let word_space=|c|matches!(c,' '| '\t' | '\n');
    let byte=text.byte(at);
    let prev=&text.text[..byte];let next=&text.text[byte..];
    let line = |direction| {
        let sc = e.value(scene(e, t)?)?;
        let style = e.value(text.h)?.follow("effectdata").ok_or_else(|| ShimError::missing("text style"))?;
        let size = ["r.xsch", "r.ysch"].map(|key| sc.int(key).max(1) as usize);
        move_cursor_line(style, size, at, direction, std::path::Path::new(&e.file_path()), &|path| {
            run.jail.resolve("sequencer.text_cursor_move", &path.to_string_lossy(), false).map_err(anyhow::Error::msg)
        }).map_err(files::err)
    };
    let to=match ty{
        "LINE_BEGIN"=>line(CursorLine::Start)?,"LINE_END"=>line(CursorLine::End)?,"TEXT_BEGIN"=>0,"TEXT_END"=>text.len,
        "PREVIOUS_CHARACTER"=>at.saturating_sub(1),"NEXT_CHARACTER"=>(at+1).min(text.len),
        "PREVIOUS_WORD"=>{let n=prev.chars().rev().skip_while(|&c|word_space(c)).take_while(|&c|!word_space(c)).count();let spaces=prev.chars().rev().take_while(|&c|word_space(c)).count();at-n-spaces},
        "NEXT_WORD"=>{let mut iter=next.chars().peekable();let mut n=0;while iter.peek().is_some_and(|&c|word_space(c)){iter.next();n+=1;}while iter.peek().is_some_and(|&c|!word_space(c)){iter.next();n+=1;}at+n},
        "PREVIOUS_LINE"=>line(CursorLine::Adjacent(-1))?,
        "NEXT_LINE"=>line(CursorLine::Adjacent(1))?,
        _=>at,
    };
    let start=if text.anchor[0]==text.anchor[1]{at}else{text.anchor[0]};
    e.vse_text_state(text.h,None,to,if select&&start!=to{[start,to]}else{[0,0]})?;
    Ok(FINISHED)
}
pub(super) fn set_cursor(run:&mut Run<'_>,p:&Map<String,Value>,t:&Targets,w:&mut Vec<String>)->Rna<&'static str>{
    if !t.invoked(){return Ok(CANCELLED);}
    let Some(begin)=event_point(t,false)else{return Ok("PASS_THROUGH");};
    let e=&mut *run.engine;
    let view=View::get(e,t)?;
    let text=get(e,t)?;
    let scene=e.value(scene(e,t)?)?;
    let strip=e.value(text.h)?;
    let data=strip.follow("data").ok_or_else(||ShimError::missing("strip data"))?;
    let style=strip.follow("effectdata").ok_or_else(||ShimError::missing("text style"))?;
    let sx=scene.int("r.xsch").max(1) as usize;
    let sy=scene.int("r.ysch").max(1) as usize;
    let px=f64::from(scene.float("r.xasp")/scene.float("r.yasp").max(f32::EPSILON)).max(f64::EPSILON);
    let convert=|point|{
        let [mut x, mut y]=view.to_view(point);
        x/=px;
        if strip.int("flag")&(1<<11)!=0{x=-x;}
        if strip.int("flag")&(1<<12)!=0{y=-y;}
        if let Some(tr)=data.follow("transform"){
            let [ox,oy]=tr.floats::<2>("origin");
            let [cx,cy]=[(f64::from(ox)-0.5)*sx as f64,(f64::from(oy)-0.5)*sy as f64];
            x-=f64::from(tr.float("xofs"))+cx;
            y-=f64::from(tr.float("yofs"))+cy;
            let (sin,cos)=f64::from(tr.float("rotation")).sin_cos();
            [x,y]=[(cos*x+sin*y)/f64::from(tr.float("scale_x"))+cx,(-sin*x+cos*y)/f64::from(tr.float("scale_y"))+cy];
        }
        [(x+sx as f64*0.5) as f32,(sy as f64*0.5-y) as f32]
    };
    let mut points=vec![convert(begin)];
    if let Some(end)=event_point(t,true){points.push(convert(end));}
    let blend=e.file_path();
    let (hits,inside)=crate::handlers::render::vse::text::pick(style,[sx,sy],&points,std::path::Path::new(&blend),&|path|{
        run.jail.resolve("sequencer.text_cursor_set",&path.to_string_lossy(),false).map_err(anyhow::Error::msg)
    }).map_err(files::err)?;
    if !inside {toggle(e,p,t,w)?;return Ok("CANCELLED|PASS_THROUGH");}
    let select=operator_bool(p,"select_text",false)?;
    let last=*hits.last().unwrap_or(&0);
    let selection=if select{[text.cursor,last]}else if hits.len()>1{[hits[0],last]}else{[0,0]};
    e.vse_text_state(text.h,None,last,selection)?;
    Ok(FINISHED)
}
