use crate::{
    backend::{Backend, Request, Response, Target},
    model::{Kind, Resource},
};
use anyhow::{Result, ensure};
use ratatui::{Terminal, backend::TestBackend};
use serde::Serialize;
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Serialize)]
pub struct Report {
    pub resources: usize,
    pub iterations: usize,
    pub render_p50_ms: f64,
    pub render_p95_ms: f64,
    pub rss_before_bytes: Option<u64>,
    pub rss_after_bytes: Option<u64>,
    pub rss_delta_bytes: Option<u64>,
    pub pagination_pages: usize,
    pub pagination_loaded: usize,
    pub pagination_ms: f64,
    pub cancellation_ms: f64,
    pub warnings: Vec<String>,
}

fn rss() -> Result<u64> {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()?;
    ensure!(output.status.success(), "ps could not sample process RSS");
    Ok(std::str::from_utf8(&output.stdout)?.trim().parse::<u64>()? * 1024)
}

#[cfg(unix)]
fn executable(path: &std::path::Path, source: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, source)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}
#[cfg(not(unix))]
fn executable(_path: &std::path::Path, _source: &str) -> Result<()> {
    anyhow::bail!("The offline backend benchmark currently requires Unix")
}

pub fn run(count: usize, iterations: usize) -> Result<Report> {
    ensure!(
        (1000..=100000).contains(&count),
        "Benchmark resources must be 1000–100000"
    );
    ensure!(
        (1..=30).contains(&iterations),
        "Benchmark iterations must be 1–30"
    );
    let mut warnings=vec!["Synthetic nodes at 150x45 terminal cells. Pagination/cancellation use the production backend with a local fixture, not a Kubernetes API server. RSS is process-wide and timings are hardware-dependent.".into()];
    let before = match rss() {
        Ok(value) => Some(value),
        Err(error) => {
            warnings.push(format!("RSS unavailable: {error:#}"));
            None
        }
    };
    let directory = tempfile::tempdir()?;
    let program = directory.path().join("kubectl-fixture");
    let rows:Vec<Resource>=(0..count).map(|i| {
        let raw=json!({"apiVersion":"v1","kind":"Node","metadata":{"name":format!("worker-{i}"),"uid":format!("benchmark-{i}")},
            "status":{"conditions":[{"type":"Ready","status":"True"}],"nodeInfo":{"kubeletVersion":"v1.34.0"}}});
        Resource{name:format!("worker-{i}"),namespace:None,uid:format!("benchmark-{i}"),
            status:"Ready".into(),summary:"v1.34.0".into(),raw}
    }).collect();
    let pages = count.div_ceil(100);
    let mut script = String::from("#!/bin/sh\nfor arg do\ncase \"$arg\" in\n");
    for page in 1..pages {
        script.push_str(&format!(
            "*continue=page-{page}) exec /bin/cat \"$0.page-{page}\" ;;\n"
        ));
    }
    script.push_str("esac\ndone\nexec /bin/cat \"$0.page-0\"\n");
    for (page, chunk) in rows.chunks(100).enumerate() {
        let next = if page + 1 < pages {
            format!("page-{}", page + 1)
        } else {
            String::new()
        };
        std::fs::write(
            directory
                .path()
                .join(format!("kubectl-fixture.page-{page}")),
            serde_json::to_vec(
                &json!({"metadata":{"continue":next,"resourceVersion":"benchmark"},
                "items":chunk.iter().map(|row|&row.raw).collect::<Vec<_>>()}),
            )?,
        )?;
    }
    executable(&program, &script)?;
    let backend = Backend::for_benchmark(program, Arc::new(AtomicBool::new(false)));
    let target = Target {
        context: "synthetic-benchmark".into(),
        namespace: None,
    };
    let pagination_start = Instant::now();
    let Response::Rows(loaded) = backend
        .execute(Request::Fetch {
            target: target.clone(),
            kind: Kind::Nodes,
        })?
        .response
    else {
        anyhow::bail!("Benchmark returned no node rows")
    };
    let pagination_ms = pagination_start.elapsed().as_secs_f64() * 1000.;
    ensure!(
        loaded.len() == count,
        "Pagination did not preserve all resources"
    );
    let mut app = crate::app::App::new(None, true, None);
    app.target = target.clone();
    app.view = crate::app::View::Resources;
    app.rows = loaded;
    let mut terminal = Terminal::new(TestBackend::new(150, 45))?;
    let mut times = Vec::new();
    for _ in 0..iterations {
        let start = Instant::now();
        terminal.draw(|frame| crate::ui::draw(frame, &app))?;
        times.push(start.elapsed().as_secs_f64() * 1000.);
    }
    times.sort_by(f64::total_cmp);
    let after = match rss() {
        Ok(value) => Some(value),
        Err(error) => {
            warnings.push(format!("RSS unavailable: {error:#}"));
            None
        }
    };
    let slow = directory.path().join("slow-kubectl");
    executable(
        &slow,
        "#!/bin/sh\n: > \"$0.started\"\n/bin/sleep 5\nprintf '{\"items\":[]}'\n",
    )?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel = cancelled.clone();
    let task = std::thread::spawn(move || {
        Backend::for_benchmark(slow, cancel).execute(Request::Fetch {
            target,
            kind: Kind::Nodes,
        })
    });
    let started = directory.path().join("slow-kubectl.started");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !started.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    let did_start = started.exists();
    let cancel_start = Instant::now();
    cancelled.store(true, Ordering::Relaxed);
    let result = task
        .join()
        .map_err(|_| anyhow::anyhow!("Cancellation benchmark panicked"))?;
    ensure!(did_start, "Cancellation fixture did not start");
    ensure!(result.is_err(), "Cancelled read returned success");
    let cancellation_ms = cancel_start.elapsed().as_secs_f64() * 1000.;
    Ok(Report {
        resources: count,
        iterations,
        render_p50_ms: times[(iterations - 1) / 2],
        render_p95_ms: times[(iterations * 95).div_ceil(100).saturating_sub(1)],
        rss_before_bytes: before,
        rss_after_bytes: after,
        rss_delta_bytes: before.zip(after).map(|(a, b)| b.saturating_sub(a)),
        pagination_pages: pages,
        pagination_loaded: count,
        pagination_ms,
        cancellation_ms,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn benchmark_measures_real_rendering_pages_and_read_cancellation() {
        let report = run(1000, 2).unwrap();
        assert_eq!(report.pagination_loaded, 1000);
        assert_eq!(report.pagination_pages, 10);
        assert!(report.render_p95_ms >= report.render_p50_ms);
        assert!(report.cancellation_ms < 2000.);
        assert!(!report.warnings.is_empty());
        assert!(run(0, 2).is_err());
    }
}
