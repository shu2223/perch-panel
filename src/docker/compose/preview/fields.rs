//! Compare only the unambiguous part of a Compose model. Never interpolate,
//! open a referenced path or echo arbitrary YAML keys, values or diagnostics.
use crate::model::Service;
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
};

type Object = Map<String, Value>;
pub(super) const FIELDS: [&str; 4] = ["镜像引用", "发布端口", "命名卷挂载", "依赖服务"];
const PORT_NOTE: &str = "含动态端口、范围或未识别的绑定。";
const VOLUME_NOTE: &str = "含目录、匿名挂载或无法确定的卷。请另查挂载详情。";
const VOLUME_OPTIONS: &str = "只核对卷名、容器路径和读写模式。其他卷设置请另查。";
const DEPEND_NOTE: &str = "依赖不完整或有未列出的服务。";
const IMAGE_NOTE: &str = "缺少明确的镜像引用，或引用里仍有变量。";
const LIMIT: usize = 32;

#[derive(Default, Debug)]
pub(super) struct Field {
    pub values: Vec<String>,
    pub note: Option<&'static str>,
}
impl Field {
    fn missing(note: &'static str) -> Self {
        Self {
            values: vec![],
            note: Some(note),
        }
    }
    fn values(mut values: Vec<String>) -> Self {
        values.sort();
        Self { values, note: None }
    }
    pub fn confirmed(&self) -> bool {
        self.note.is_none()
    }
}

#[derive(Debug)]
pub(super) struct Proposed {
    pub fields: [Field; 4],
    pub other: bool,
    pub access: bool,
    pub bindings: BTreeSet<(u16, &'static str)>,
    pub elevated: bool,
}
#[derive(Debug)]
pub(super) struct Config {
    pub volumes: BTreeMap<String, bool>, // actual name -> explicitly external
    pub services: BTreeMap<String, Proposed>,
    pub other: bool,
}

pub(super) fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn image(text: Option<&str>) -> Field {
    if let Some(reference) = text
        && reference.len() <= 320
        && let (name, digest) = reference
            .split_once('@')
            .map_or((reference, None), |(n, h)| (n, Some(h)))
        && !name.is_empty()
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-:/".contains(&b))
        && !name.contains("//")
        && digest.is_none_or(crate::engine::valid_image_id)
    {
        return Field::values(vec![reference.to_owned()]);
    }
    Field::missing(IMAGE_NOTE)
}

fn number(s: &str) -> Option<u16> {
    if s.len() > 5 || !s.bytes().all(|v| v.is_ascii_digit()) {
        return None;
    }
    s.parse::<u16>().ok().filter(|v| *v != 0)
}

// The absence of host_ip is meaningful. The engine may have a custom default.
struct Binding {
    text: String,
    outside: bool,
    implicit: bool,
    host_port: u16,
    protocol: &'static str,
}
fn port(item: &Value) -> Option<Binding> {
    let (host, published, target, protocol) = if let Some(short) = item.as_str() {
        let (ports, proto) = short.split_once('/').unwrap_or((short, "tcp"));
        let (source, internal) = ports.rsplit_once(':')?;
        let (host, external) = source
            .rsplit_once(':')
            .map_or((None, source), |(h, p)| (Some(h), p));
        (host, external, internal, proto)
    } else {
        let obj = item.as_object()?;
        if obj.keys().any(|k| {
            !matches!(
                k.as_str(),
                "host_ip" | "published" | "target" | "protocol" | "mode" | "name" | "app_protocol"
            )
        }) || obj
            .get("mode")
            .is_some_and(|v| !matches!(v.as_str(), Some("ingress" | "host")))
        {
            return None;
        }
        let host = match obj.get("host_ip") {
            Some(value) => Some(value.as_str()?),
            None => None,
        };
        (
            host,
            obj.get("published")?.as_str()?,
            obj.get("target")?.as_str()?,
            obj.get("protocol").map_or(Some("tcp"), Value::as_str)?,
        )
    };
    let (public, private) = (number(published)?, number(target)?);
    let protocol = match protocol {
        "tcp" => "tcp",
        "udp" => "udp",
        "sctp" => "sctp",
        _ => return None,
    };
    let (ip, outside) = match host {
        None => ("*".to_owned(), true),
        Some(ip) => {
            let addr = ip
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(ip)
                .parse::<IpAddr>()
                .ok()?;
            (
                match addr {
                    IpAddr::V4(v) => v.to_string(),
                    IpAddr::V6(v) => format!("[{v}]"),
                },
                !addr.is_loopback(),
            )
        }
    };
    Some(Binding {
        text: format!("{ip}:{public} → {private}/{protocol}"),
        outside,
        implicit: host.is_none(),
        host_port: public,
        protocol,
    })
}

fn array(value: Option<&Value>) -> Option<&[Value]> {
    match value {
        None => Some(&[]),
        Some(v) => v.as_array().filter(|a| a.len() <= LIMIT).map(Vec::as_slice),
    }
}

fn ports(service: &Object, checks: &mut BTreeSet<(u16, &'static str)>) -> (Field, bool) {
    let Some(items) = array(service.get("ports")) else {
        return (Field::missing(PORT_NOTE), false);
    };
    let mut result = Field::default();
    let mut outside = false;
    for item in items {
        if let Some(binding) = port(item) {
            result.values.push(binding.text);
            outside |= binding.outside;
            if binding.protocol != "sctp" {
                checks.insert((binding.host_port, binding.protocol));
            }
            if binding.implicit {
                result
                    .note
                    .get_or_insert("星号表示未指定主机地址，实际绑定取决于 Docker 设置。");
            }
        } else {
            result.note = Some(PORT_NOTE);
        }
    }
    result.values.sort();
    (result, outside)
}

struct Volume {
    name: String,
    external: bool,
    options: bool,
}

fn named_volume(project: &str, key: &str, declarations: Option<&Value>) -> Option<Volume> {
    if !label(key) {
        return None;
    }
    let definition = declarations?.as_object()?.get(key)?;
    let mut external = false;
    let mut extra = false;
    let mut explicit = None;
    if !definition.is_null() {
        let obj = definition.as_object()?;
        extra = obj
            .keys()
            .any(|k| !matches!(k.as_str(), "external" | "name"));
        if let Some(flag) = obj.get("external") {
            external = match flag.as_str()? {
                "true" => true,
                "false" => false,
                _ => return None,
            };
        }
        if let Some(v) = obj.get("name") {
            explicit = Some(v.as_str()?);
        }
    }
    let actual = match explicit {
        Some(s) if label(s) => s.to_owned(),
        Some(_) => return None,
        None if external => key.to_owned(),
        None => format!("{project}_{key}"),
    };
    label(&actual).then_some(Volume {
        name: actual,
        external,
        options: extra,
    })
}

fn destination(s: &str) -> bool {
    s.starts_with('/')
        && s.len() <= 256
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_.-+".contains(&b))
        && !s.contains("//")
        && !s.split('/').any(|p| matches!(p, "." | ".."))
}

fn mount(item: &Value, project: &str, definitions: Option<&Value>) -> Option<(String, Volume)> {
    let (key, target, read_only, extra) = if let Some(short) = item.as_str() {
        let mut parts = short.split(':');
        let key = parts.next()?;
        let target = parts.next()?;
        let ro = match parts.next() {
            Some("ro") => true,
            Some("rw") | None => false,
            _ => return None,
        };
        if parts.next().is_some() {
            return None;
        }
        (key, target, ro, false)
    } else {
        let obj = item.as_object()?;
        if obj.get("type")?.as_str()? != "volume" {
            return None;
        }
        let ro = match obj.get("read_only") {
            Some(v) if v.as_str() == Some("true") => true,
            Some(v) if v.as_str() == Some("false") => false,
            None => false,
            _ => return None,
        };
        let extra = obj.iter().any(|(key, value)| match key.as_str() {
            "source" | "type" | "target" | "read_only" => false,
            "volume" => !value.as_object().is_some_and(Map::is_empty),
            _ => true,
        });
        (
            obj.get("source")?.as_str()?,
            obj.get("target")?.as_str()?,
            ro,
            extra,
        )
    };
    let mut volume = named_volume(project, key, definitions)?;
    volume.options |= extra;
    if !destination(target) {
        return None;
    }
    let access = if read_only { "（只读）" } else { "" };
    Some((format!("{} → {target}{access}", volume.name), volume))
}

fn volumes(
    service: &Object,
    project: &str,
    definitions: Option<&Value>,
    uses: &mut BTreeMap<String, bool>,
) -> Field {
    let Some(items) = array(service.get("volumes")) else {
        return Field::missing(VOLUME_NOTE);
    };
    let mut field = Field::default();
    for item in items {
        if let Some((line, volume)) = mount(item, project, definitions) {
            field.values.push(line);
            *uses.entry(volume.name).or_default() |= volume.external;
            if volume.options {
                field.note.get_or_insert(VOLUME_OPTIONS);
            }
        } else {
            field.note = Some(VOLUME_NOTE);
        }
    }
    if service.contains_key("volumes_from") || service.contains_key("tmpfs") {
        field.note = Some(VOLUME_NOTE);
    }
    field.values.sort();
    field
}

fn dependencies(service: &Object, services: &Object) -> Field {
    let Some(depends) = service.get("depends_on") else {
        return Field::default();
    };
    let names = match depends {
        Value::Object(obj) if obj.len() <= LIMIT => {
            Some(obj.keys().map(String::as_str).collect::<Vec<_>>())
        }
        Value::Array(list) if list.len() <= LIMIT => list.iter().map(Value::as_str).collect(),
        _ => None,
    };
    if let Some(names) = names
        && names.iter().all(|name| services.contains_key(*name))
    {
        return Field::values(names.into_iter().map(str::to_owned).collect());
    }
    Field::missing(DEPEND_NOTE)
}

pub(super) fn config(project: &str, input: &str) -> Result<Config, &'static str> {
    let document = super::document::load(input)?;
    let root = document
        .as_object()
        .ok_or("请提交含 services 的 Compose 配置。")?;
    if root
        .get("name")
        .is_some_and(|name| name.as_str() != Some(project))
    {
        return Err("顶层 name 与当前项目名不一致。请核对项目，或使用部署时的实际项目名。");
    }
    if root.contains_key("include") {
        return Err("不会读取 include 指向的文件。请提交合并并脱敏后的单份配置。");
    }
    let services = root
        .get("services")
        .and_then(Value::as_object)
        .filter(|items| !items.is_empty() && items.len() <= LIMIT)
        .ok_or("需要 services 映射。一次可核对 1 至 32 个服务。")?;
    let mut config = Config {
        volumes: BTreeMap::new(),
        services: BTreeMap::new(),
        other: root
            .keys()
            .any(|s| !matches!(s.as_str(), "version" | "name" | "services" | "volumes")),
    };
    for (name, model) in services {
        if !label(name) {
            return Err("服务名需要使用简短的英文字母、数字、点、连字符或下划线。");
        }
        let fields = model.as_object().ok_or("每个服务都需要一组配置字段。")?;
        if fields.contains_key("extends") {
            return Err("不会读取 extends 引用。请提交展开并脱敏后的服务配置。");
        }
        let mut bindings = BTreeSet::new();
        let (ports, access) = ports(fields, &mut bindings);
        let proposed = Proposed {
            fields: [
                image(fields.get("image").and_then(Value::as_str)),
                ports,
                volumes(fields, project, root.get("volumes"), &mut config.volumes),
                dependencies(fields, services),
            ],
            other: fields
                .keys()
                .any(|s| !matches!(s.as_str(), "image" | "ports" | "volumes" | "depends_on")),
            access,
            bindings,
            elevated: fields.keys().any(|s| {
                matches!(
                    s.as_str(),
                    "privileged"
                        | "devices"
                        | "cap_add"
                        | "network_mode"
                        | "pid"
                        | "security_opt"
                        | "ipc"
                        | "userns_mode"
                )
            }),
        };
        config.services.insert(name.clone(), proposed);
    }
    Ok(config)
}

pub(super) fn current(service: &Service) -> [Field; 4] {
    let published =
        if matches!(service.state.as_str(), "running" | "paused") && service.ports.len() <= LIMIT {
            Field::values(service.ports.clone())
        } else {
            Field::missing("容器未运行或端口过多，无法核对当前发布情况。")
        };
    let mounts = if service.volume_names.len() == service.mounts.len()
        && service.mounts.len() <= LIMIT
        && service.mounts.iter().all(|entry| {
            entry.split_once(" → ").is_some_and(|(name, path)| {
                label(name)
                    && service.volume_names.iter().any(|v| v == name)
                    && destination(path.strip_suffix("（只读）").unwrap_or(path))
            })
        }) {
        Field::values(service.mounts.clone())
    } else {
        Field::missing(VOLUME_NOTE)
    };
    let depends =
        if service.depends_on.len() <= LIMIT && service.depends_on.iter().all(|s| label(s)) {
            Field::values(service.depends_on.clone())
        } else {
            Field::missing(DEPEND_NOTE)
        };
    [image(Some(&service.image)), published, mounts, depends]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::compose::preview::{EXAMPLE, Kind, Row};

    #[test]
    fn config_compares_each_container_and_sorts_input() {
        let demo = crate::demo::Demo::default().snapshot();
        let current = demo
            .services
            .iter()
            .find(|s| s.name == "blog-web-1")
            .unwrap();
        let mut other = current.clone();
        other.ports = vec!["127.0.0.1:8090 → 80/tcp".into()];
        let c = config("blog", EXAMPLE).unwrap();
        let web = c.services.get("web").unwrap();
        assert_eq!(
            Row::new("web", Some(current), Some(web)).kind,
            Kind::Changed
        );
        assert_eq!(Row::new("web", Some(&other), Some(web)).kind, Kind::Match);
        assert_eq!(Row::new("web", Some(current), None).kind, Kind::Current);
        assert_eq!(Row::new("web", None, Some(web)).kind, Kind::Proposed);
        other.state = "exited".into();
        assert_eq!(Row::new("web", Some(&other), Some(web)).kind, Kind::Review);
        assert!(!web.access);
    }

    #[test]
    fn long_ports_network_scopes_and_volume_names_are_distinct() {
        let yaml = r#"
services:
  web:
    image: registry.local:5000/site:test
    ports:
      - target: 80
        published: "8192"
        host_ip: "::1"
        protocol: udp
      - "127.0.0.1:9000:90"
    depends_on: {db: {condition: service_healthy}}
    volumes:
      - shared:/a:ro
      - type: volume
        source: data
        target: /b
      - cache:/c
  db: {image: redis}
volumes:
  shared: {external: true}
  data: {name: old_data}
  cache:
"#;
        let result = config("demo", yaml).unwrap();
        let web = &result.services["web"];
        assert!(web.fields.iter().all(Field::confirmed));
        assert_eq!(
            web.fields[1].values,
            ["127.0.0.1:9000 → 90/tcp", "[::1]:8192 → 80/udp"]
        );
        assert_eq!(
            web.fields[2].values,
            ["demo_cache → /c", "old_data → /b", "shared → /a（只读）"]
        );
        assert_eq!(web.fields[3].values, ["db"]);
        assert!(!web.access);
        assert_eq!(
            web.bindings.iter().copied().collect::<Vec<_>>(),
            [(8192, "udp"), (9000, "tcp")]
        );
        let unspecified = yaml.replace("127.0.0.1:9000", "9000");
        let result = config("demo", &unspecified).unwrap();
        assert!(result.services["web"].access);
        assert!(!result.services["web"].fields[1].confirmed());
    }

    #[test]
    fn unrecognized_bindings_and_other_fields_never_turn_into_a_match() {
        let raw = r#"
services:
  api:
    image: "$APP_IMAGE"
    ports: ["127.0.0.1:100-110:8000-8010", "0.0.0.0:8080:80"]
    volumes: ["/private-demo:/data", "missing:/files"]
    depends_on: [unavailable]
    cap_add: [NET_ADMIN]
    environment: {TOKEN: private-demo}
"#;
        let report = config("demo", raw).unwrap();
        let service = &report.services["api"];
        assert!(service.other && service.elevated && service.access);
        assert!(!service.fields.iter().any(Field::confirmed));
        assert!(!format!("{report:?}").contains("private-demo"));
        assert_eq!(service.fields[1].values, ["0.0.0.0:8080 → 80/tcp"]);
        assert!(
            image(Some("example:secret@registry/app:v2"))
                .values
                .is_empty()
        );
        assert!(!image(Some("https://example.invalid/image")).confirmed());
        assert!(image(Some(&format!("site@sha256:{}", "ab".repeat(32)))).confirmed());
    }

    #[test]
    fn only_one_matching_existing_project_and_bounded_service_maps() {
        for raw in [
            "name: other\nservices: {db: {image: redis}}",
            "include: [unknown]\nservices: {db: {image: redis}}",
            "services: {db: {extends: secret-demo}}",
            "services: {../dir: {image: redis}}",
            "services: {}",
            "services: [a,b]",
            "services: {db: null}",
        ] {
            assert!(!config("demo", raw).unwrap_err().contains("secret-demo"));
        }
        let large = (0..33)
            .map(|i| format!("  item{i}: {{image: test}}\n"))
            .collect::<String>();
        assert!(config("demo", &format!("services:\n{large}")).is_err());
    }
}
