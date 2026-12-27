//! OpenTimelineIO interchange. All positions are scene frames; end frames are exclusive.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

#[derive(Default)]
pub struct Timeline {
    pub name:String,
    pub rate:f64,
    pub origin:i32,
    pub duration:i32,
    pub tracks:Vec<Track>,
    pub markers:Vec<(i32,String)>,
    pub resolve:bool,
    pub metadata:serde_json::Map<String,Value>,
}
#[derive(Default)]
pub struct Track {
    pub name:String,
    pub channel:i32,
    pub audio:bool,
    pub muted:bool,
    pub locked:bool,
    pub clips:Vec<Clip>,
}
#[derive(Default)]
pub struct Clip {
    pub name:String,
    pub start:i32,
    pub duration:i32,
    pub source_start:i32,
    pub source_duration:i32,
    pub source_seconds:Option<f64>,
    pub media:Media,
    pub muted:bool,
    pub properties:serde_json::Map<String,Value>,
    pub metadata:serde_json::Map<String,Value>,
    pub effects:Vec<Value>,
}
#[derive(Default)]
pub enum Media {
    #[default]
    Missing,
    External(String),
    Images{directory:String,prefix:String,suffix:String,first:i32,step:i32,padding:usize},
    Generator { kind:String, parameters:Value, metadata:Value },
    Nested(Vec<Track>),
    Transition{input:i32,output:i32},
}
fn kind(v:&Value)->&str{v["OTIO_SCHEMA"].as_str().unwrap_or("").split('.').next().unwrap_or("")}
fn string(v:&Value)->String{v.as_str().unwrap_or("").to_owned()}
fn time(v:&Value,rate:f64)->i32{
    let base=v["rate"].as_f64().filter(|&v|v>0.).unwrap_or(rate);
    (v["value"].as_f64().unwrap_or(0.)*rate/base).round() as i32
}
fn range(v:&Value,rate:f64)->[i32;2]{[time(&v["start_time"],rate),time(&v["duration"],rate)]}
fn seconds(v: &Value, rate: f64) -> f64 {
    v["value"].as_f64().unwrap_or(0.) / v["rate"].as_f64().filter(|&v| v > 0.).unwrap_or(rate)
}

fn foreign_metadata(object: &Value) -> serde_json::Map<String,Value> {
    let mut metadata=object["metadata"].as_object().cloned().unwrap_or_default();
    metadata.remove("blender");
    metadata
}
fn track_list(v:&Value,rate:f64,origin:i32)->(Vec<Track>,i32){
    let mut tracks=Vec::new();let mut duration=0;
    if let Some(children)=v["children"].as_array(){
        let mut channel=0i32;
        for row in children.iter().filter(|row|kind(row)=="Track"){
            channel=row["metadata"]["blender"]["channel"].as_i64().and_then(|v|i32::try_from(v).ok()).unwrap_or_else(||channel.saturating_add(1));
            let mut track=Track{name:string(&row["name"]),channel,audio:row["kind"]=="Audio",muted:row["enabled"]==false,locked:row["metadata"]["Resolve_OTIO"]["Locked"]==true,..Default::default()};
            let mut cursor=origin;
            if let Some(items)=row["children"].as_array(){
                for item in items{
                    let sources=&item["media_references"];
                    let asset=item["active_media_reference_key"].as_str().and_then(|key|sources.get(key)).or_else(||item.get("media_reference")).unwrap_or(&Value::Null);
                    let available=range(&asset["available_range"],rate);
                    let trimmed=if item["source_range"].is_null(){&asset["available_range"]}else{&item["source_range"]};
                    let [_,span]=range(trimmed,rate);
                    let source_seconds=seconds(&trimmed["start_time"],rate)-seconds(&asset["available_range"]["start_time"],rate);
                    let src=(source_seconds*rate).round() as i32;
                    let props=item["metadata"]["blender"]["strip"].as_object().cloned().unwrap_or_default();
                    let media=match kind(item){
                        "Gap"=>{cursor=cursor.saturating_add(span);continue;},
                        "Stack"=>{
                            let nested_rate=props.get("source_scene_rate").and_then(Value::as_f64).filter(|r|r.is_finite()&&*r>0.).unwrap_or(rate);
                            let nested_start=props.get("source_scene_start").and_then(Value::as_i64).and_then(|n|i32::try_from(n).ok()).unwrap_or_else(||cursor.saturating_sub(src));
                            Media::Nested(track_list(item,nested_rate,nested_start).0)
                        },
                        "Transition"=>Media::Transition{input:time(&item["in_offset"],rate),output:time(&item["out_offset"],rate)},
                        _=>match kind(asset){
                            "ExternalReference"=>Media::External(string(&asset["target_url"])),
                            "GeneratorReference"=>Media::Generator{kind:string(&asset["generator_kind"]),
                                parameters:asset["parameters"].clone(),metadata:asset["metadata"].clone()},
                            "ImageSequenceReference"=>Media::Images{directory:string(&asset["target_url_base"]),prefix:string(&asset["name_prefix"]),suffix:string(&asset["name_suffix"]),first:asset["start_frame"].as_i64().unwrap_or_default() as i32,step:asset["frame_step"].as_i64().unwrap_or(1) as i32,padding:asset["frame_zero_padding"].as_u64().and_then(|v|usize::try_from(v).ok()).unwrap_or_default()},
                            _=>Media::Missing,
                        },
                    };
                    let effects=item["effects"].as_array().cloned().unwrap_or_default();
                    let source_duration=available[1];
                    let span=if span==0 {if let Media::Nested(nested)=&media{nested.iter().flat_map(|t|&t.clips).map(|c|c.start+c.duration-cursor).max().unwrap_or(0)}else{span}}else{span};
                    let transition=matches!(media,Media::Transition{..});
                    track.clips.push(Clip{name:string(&item["name"]),start:cursor,duration:span,source_start:src,
                        source_duration,source_seconds:Some(source_seconds),media,muted:item["enabled"]==false||item["metadata"]["blender"]["muted"]==true,
                        properties:props,metadata:foreign_metadata(item),effects});
                    if !transition{cursor=cursor.saturating_add(span);}
                }
            }
            duration=duration.max(cursor.saturating_sub(origin));
            tracks.push(track);
        }
    }
    (tracks,duration)
}
pub fn import(data:&[u8],default_rate:f64,default_start:i32)->Result<Timeline>{
    let value:Value=serde_json::from_slice(data).context("invalid OpenTimelineIO document")?;
    ensure!(kind(&value)=="Timeline","expected an OpenTimelineIO Timeline");
    let timecode=&value["global_start_time"];
    let rate=timecode["rate"].as_f64().filter(|&v|v>0.).unwrap_or(default_rate);
    let origin=if timecode.is_null(){default_start}else{time(timecode,rate)};
    let stack=&value["tracks"];
    let (tracks,duration)=track_list(stack,rate,origin);
    let markers=stack["markers"].as_array().into_iter().flatten().map(|m|(origin.saturating_add(range(&m["marked_range"],rate)[0]),string(&m["name"]))).collect();
    Ok(Timeline{name:string(&value["name"]),rate,origin,duration,tracks,markers,
        resolve:value["metadata"]["Resolve_OTIO"].is_object(),metadata:foreign_metadata(&value)})
}
fn rational(value:i32,rate:f64)->Value{json!({"OTIO_SCHEMA":"RationalTime.1","rate":rate,"value":value})}
fn time_range(at:i32,duration:i32,rate:f64)->Value{json!({"OTIO_SCHEMA":"TimeRange.1","start_time":rational(at,rate),"duration":rational(duration,rate)})}
fn base(schema:&str,name:&str)->Value{json!({"OTIO_SCHEMA":schema,"name":name,"metadata":{}})}
fn item(v:&mut Value,sr:Value,muted:bool){v["source_range"]=sr;v["effects"]=json!([]);v["markers"]=json!([]);v["enabled"]=json!(!muted);}
fn track_rows(tracks:&[Track],origin:i32,rate:f64,resolve:bool)->Vec<Value>{
    tracks.iter().map(|track|{
        let mut out=base("Track.1",&track.name);item(&mut out,Value::Null,track.muted);
        out["kind"]=json!(if track.audio{"Audio"}else{"Video"});
        out["metadata"]["blender"]["channel"]=json!(track.channel);
        if resolve{out["metadata"]["Resolve_OTIO"]["Locked"]=json!(track.locked);}
        let mut ordered=track.clips.iter().collect::<Vec<_>>();ordered.sort_by_key(|c|(c.start,c.duration));
        let mut pos=origin;let mut clips=Vec::new();
        for c in ordered{
            if c.start>pos{let mut gap=base("Gap.1","");item(&mut gap,time_range(0,c.start-pos,rate),false);clips.push(gap);pos=c.start;}
            let mut source=time_range(c.source_start,c.duration,rate);
            if let Some(seconds)=c.source_seconds {
                source["start_time"]["value"]=json!(seconds*rate);
            }
            let avail=time_range(0,c.source_duration.max(1),rate);
            let mut out=match &c.media{
                Media::Nested(tracks)=>{
                    let nested_rate=c.properties.get("source_scene_rate").and_then(Value::as_f64).unwrap_or(rate);
                    let nested_start=c.properties.get("source_scene_start").and_then(Value::as_i64).and_then(|n|i32::try_from(n).ok()).unwrap_or_else(||c.start.saturating_sub(c.source_start));
                    let mut stack=base("Stack.1",&c.name);
                    item(&mut stack,source,c.muted);
                    stack["children"]=json!(track_rows(tracks,nested_start,nested_rate,resolve));
                    stack
                },
                Media::Transition{input,output}=>{let mut t=base("Transition.1",&c.name);t["transition_type"]=json!(if c.properties.get("type").is_some_and(|v|v=="WIPE"){"Custom"}else{"SMPTE_Dissolve"});t["in_offset"]=rational(*input,rate);t["out_offset"]=rational(*output,rate);t},
                media=>{
                    let mut clip=base("Clip.2",&c.name);
                    item(&mut clip,source,c.muted);
                    let mut m=match media{
                        Media::External(path)=>{let mut r=base("ExternalReference.1","");r["target_url"]=json!(path);r},
                        Media::Images{directory,prefix,suffix,first,step,padding}=>{
                            let mut r=base("ImageSequenceReference.1","");r["target_url_base"]=json!(directory);r["name_prefix"]=json!(prefix);r["name_suffix"]=json!(suffix);r["start_frame"]=json!(first);r["frame_step"]=json!(step);r["frame_zero_padding"]=json!(padding);r["rate"]=json!(rate);r["missing_frame_policy"]=json!("error");r
                        }
                        Media::Generator{kind,parameters,metadata}=>{
                            let mut r=base("GeneratorReference.1",&c.name);
                            r["generator_kind"]=json!(kind);r["parameters"]=parameters.clone();
                            if metadata.is_object(){r["metadata"]=metadata.clone();}
                            r
                        },
                        _=>base("MissingReference.1",&c.name),
                    };
                    m["available_range"]=avail;
                    m["available_image_bounds"]=Value::Null;
                    clip["media_references"]=json!({"DEFAULT_MEDIA":m});clip["active_media_reference_key"]=json!("DEFAULT_MEDIA");
                    clip
                },
            };
            out["metadata"]=json!(c.metadata);
            out["metadata"]["blender"]["strip"]=json!(c.properties);
            if matches!(c.media,Media::Transition{..})&&c.muted{out["metadata"]["blender"]["muted"]=json!(true);}
            if !c.effects.is_empty(){out["effects"]=json!(c.effects);}
            if !matches!(c.media,Media::Transition{..}){pos=c.start.saturating_add(c.duration);}
            clips.push(out);
        }
        out["children"]=json!(clips);out
    }).collect()
}
pub fn export(t:&Timeline)->Result<Vec<u8>>{
    let mut root=base("Timeline.1",&t.name);root["global_start_time"]=rational(t.origin,t.rate);
    let mut stack=base("Stack.1","tracks");item(&mut stack,Value::Null,false);
    stack["children"]=json!(track_rows(&t.tracks,t.origin,t.rate,t.resolve));
    stack["markers"]=json!(t.markers.iter().map(|(frame,name)|json!({"OTIO_SCHEMA":"Marker.2","name":name,"metadata":{},"color":"WHITE","marked_range":time_range(frame.saturating_sub(t.origin),1,t.rate)})).collect::<Vec<_>>());
    root["tracks"]=stack;
    root["metadata"]=json!(t.metadata);
    root["metadata"]["blender"]=json!({"version":503,"subversion":1});
    if t.resolve{root["metadata"]["Resolve_OTIO"]=json!({"Resolve OTIO Meta Version":"1.0"});}
    Ok(serde_json::to_vec_pretty(&root)?)
}
