use crate::windows::Window;
use anyhow::{Context, Result, bail, ensure};
use atspi::{
    ObjectRefOwned, Role,
    proxy::{accessible::AccessibleProxy, bus::BusProxy},
    zbus::{Connection, connection::Builder, fdo::DBusProxy, proxy::CacheProperties},
};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    time::Duration,
};

pub const DEFAULT_NODES: usize = 120;
pub const MAX_NODES: usize = 500;

pub fn inspect(
    window: &Window,
    siblings: usize,
    session_address: Option<String>,
    limit: usize,
) -> Result<Value> {
    ensure!(
        (1..=MAX_NODES).contains(&limit),
        "max_nodes must be 1 to {MAX_NODES}"
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(12), async {
                let session = match session_address {
                    Some(s) => Builder::address(s.as_str())?.build().await?,
                    None => Connection::session().await?,
                };
                let address = BusProxy::new(&session)
                    .await?
                    .get_address()
                    .await
                    .context("Finding the session's AT-SPI accessibility bus")?;
                let bus = Builder::address(address.as_str())?
                    .method_timeout(Duration::from_secs(2))
                    .build()
                    .await?;
                let root = resolve(&bus, window, siblings).await?;
                let mut tree = walk(&bus, root, limit).await?;
                tree["window_id"] = json!(window.id);
                tree["class"] = json!(window.class);
                Ok(tree)
            })
            .await
            .context("AT-SPI inspection exceeded 12 seconds")?
        })
}

async fn accessible<'a>(
    bus: &Connection,
    object: &'a ObjectRefOwned,
) -> Result<AccessibleProxy<'a>> {
    Ok(AccessibleProxy::builder(bus)
        .destination(object.name_as_str().context("Null accessible")?)?
        .path(object.path_as_str())?
        .cache_properties(CacheProperties::No)
        .build()
        .await?)
}

async fn resolve(bus: &Connection, window: &Window, siblings: usize) -> Result<ObjectRefOwned> {
    let registry = AccessibleProxy::builder(bus)
        .destination("org.a11y.atspi.Registry")?
        .path("/org/a11y/atspi/accessible/root")?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let dbus = DBusProxy::new(bus).await?;
    let mut candidates = Vec::new();
    for app in registry.get_children().await? {
        let Some(owner) = app.name() else { continue };
        let Ok(pid) = dbus
            .get_connection_unix_process_id(owner.clone().into())
            .await
        else {
            continue;
        };
        if i64::from(pid) != window.pid {
            continue;
        }
        for root in accessible(bus, &app).await?.get_children().await? {
            let proxy = accessible(bus, &root).await?;
            if matches!(
                proxy.get_role().await?,
                Role::Frame | Role::Dialog | Role::Window | Role::Alert | Role::FileChooser
            ) {
                candidates.push((proxy.name().await?, root));
            }
        }
    }
    let exact: Vec<_> = candidates
        .iter()
        .filter(|(title, _)| !title.is_empty() && title == &window.title)
        .collect();
    if let [one] = exact.as_slice() {
        return Ok(one.1.clone());
    }
    if let [(_, only)] = candidates.as_slice()
        && siblings == 1
    {
        return Ok(only.clone());
    }
    if candidates.is_empty() {
        bail!(
            "{} exposes no AT-SPI window for compositor PID {}. A screenshot can still show its UI",
            window.class,
            window.pid
        )
    }
    bail!(
        "Cannot uniquely match this window in the app's AT-SPI tree ({} candidate windows)",
        candidates.len()
    )
}

async fn walk(bus: &Connection, root: ObjectRefOwned, limit: usize) -> Result<Value> {
    let mut queue = VecDeque::from([(root, None::<usize>)]);
    let mut visited = HashSet::new();
    let mut nodes = Vec::new();
    let mut skipped = 0;
    let mut truncated = false;
    while let Some((object, parent)) = queue.pop_front() {
        if !visited.insert(object.clone()) {
            continue;
        }
        let proxy = accessible(bus, &object).await?;
        let role = match proxy.get_role().await {
            Ok(role) => role,
            Err(_) if parent.is_some() => {
                skipped += 1;
                continue;
            }
            Err(e) => return Err(e).context("Reading window role"),
        };
        let id = nodes.len();
        let mut node = json!({"id":id,"parent":parent,"role":role.name()});
        if role != Role::PasswordText
            && let Ok(name) = proxy.name().await
        {
            node["name"] = json!(name.chars().take(200).collect::<String>());
        }
        if let Ok(state) = proxy.get_state().await {
            node["states"] = json!(state.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        }
        nodes.push(node);
        if role == Role::PasswordText {
            continue;
        }
        let capacity = limit - nodes.len() - queue.len();
        // Query wide tables by index to keep the response and pending work bounded.
        let count = match proxy.child_count().await {
            Ok(n) if n >= 0 => n as usize,
            _ => {
                skipped += 1;
                continue;
            }
        };
        if count == 0 {
            continue;
        }
        if count > capacity {
            truncated = true;
            for i in 0..capacity {
                match proxy.get_child_at_index(i as i32).await {
                    Ok(child) if child.name().is_some() => queue.push_back((child, Some(id))),
                    _ => skipped += 1,
                }
            }
        } else {
            match proxy.get_children().await {
                Ok(children) => {
                    truncated |= children.len() > capacity;
                    queue.extend(
                        children
                            .into_iter()
                            .take(capacity)
                            .filter(|c| c.name().is_some())
                            .map(|c| (c, Some(id))),
                    );
                }
                Err(_) => skipped += 1,
            }
        }
    }
    Ok(json!({"nodes":nodes,"truncated":truncated,"unreadable_branches":skipped}))
}
