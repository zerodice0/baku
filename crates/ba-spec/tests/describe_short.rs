//! The short describe form accounts for every parameter of every command: shown in the
//! signature, named after it, or counted in "+N more".

use ba_spec::SpecRegistry;
use ba_spec::describe::short_value;
use ba_spec::job_options::JOB_OPTION_KEYS;

#[test]
fn every_parameter_is_accounted_for() {
    let registry = SpecRegistry::load_all();
    for spec in registry.all() {
        let signature = short_value(spec, "")
            .get("signature")
            .unwrap()
            .as_str()
            .unwrap()
            .to_string();
        let names: Vec<&String> = spec.params_schema["properties"]
            .as_object()
            .map(|properties| properties.keys().collect())
            .unwrap_or_default();
        // Names before " -> ": "name:type" items, then "+a,b" names and "+N more".
        let head = signature.split(" -> ").next().unwrap();
        let mut shown: Vec<&str> = Vec::new();
        for item in head.split(' ').skip(1) {
            match item.strip_prefix('+') {
                Some(list) => shown.extend(list.split(',')),
                None => shown.push(item.split([':', '=', '?']).next().unwrap()),
            }
        }
        let hidden = names
            .iter()
            .filter(|name| !JOB_OPTION_KEYS.contains(&name.as_str()) && !name.starts_with('_'))
            .filter(|name| !shown.contains(&name.as_str()))
            .count();
        let counted = signature
            .find(" more")
            .map(|end| {
                signature[..end]
                    .rsplit('+')
                    .next()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap()
            })
            .unwrap_or(0);
        assert_eq!(hidden, counted, "{}: {signature}", spec.name);
    }
}
