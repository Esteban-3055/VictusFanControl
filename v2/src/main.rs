#![windows_subsystem = "windows"]
mod evidence;
mod ui;
use runtime::{Action, Frame, Worker};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{cell::RefCell, io, path::PathBuf, rc::Rc, time::Duration};
use ui::{App, Node};
use victus_lab::*;
struct Lab {
    p: Profiles,
    saved: Profiles,
    path: PathBuf,
    blocked: bool,
    index: usize,
    i: usize,
    x: i32,
    manual: i32,
    target: idle::Target,
    e: Engine,
    demand: i32,
    retry: [u32; 4],
    incident: [u64; 4],
    last: u64,
    done: u64,
    note: String,
}
fn list<T: 'static + Clone>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}
impl Lab {
    fn new(path: PathBuf) -> Self {
        let (saved, blocked) = match Profiles::load(&path) {
            Ok(p) => (p, false),
            Err(e) => (Profiles::default(), e.kind() != io::ErrorKind::NotFound),
        };
        Self {
            p: saved.clone(),
            saved,
            path,
            blocked,
            index: 0,
            i: 2,
            x: 50,
            manual: 28,
            target: idle::Levels::default().target[0],
            e: Engine::default(),
            demand: 42,
            retry: [0; 4],
            incident: [0; 4],
            last: monitor::now(),
            done: 0,
            note: String::new(),
        }
    }
    fn command(&mut self, key: &str, v: i32) {
        let j = v as usize;
        self.note.clear();
        match key {
            "profile" if j < 3 => {
                self.index = j;
                self.i = 0;
            }
            "source" if j < 4 => self.p.source = j,
            "fixed" => self.p.fixed = v.clamp(0, 255),
            "preview" => self.x = v.clamp(0, 100),
            "step" => {
                self.i = (self.i as i32 + v)
                    .clamp(0, self.p.curves[self.index].points.len() as i32 - 1)
                    as usize
            }
            "nearest" => {
                self.i = self.p.curves[self.index]
                    .points
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, a)| a.x.abs_diff(v))
                    .unwrap()
                    .0
            }
            "add" => {
                if let Some(i) = self.p.curves[self.index].add(self.i) {
                    self.i = i
                }
            }
            "remove" => {
                if self.p.curves[self.index].remove(self.i) {
                    self.i -= 1
                }
            }
            "reset" => {
                self.p.curves[self.index] = Profiles::default().curves[self.index].clone();
                self.i = 0;
            }
            "discard" => {
                self.p = self.saved.clone();
                self.i = 0;
            }
            "save" if !self.blocked => {
                if self.p.save(&self.path).is_ok() {
                    self.saved = self.p.clone();
                    self.note = "Perfiles de prueba guardados".into()
                } else {
                    self.note = "Error al guardar. Cambios pendientes".into()
                }
            }
            "manual" => self.manual = v.clamp(10, 54),
            "demand" => self.demand = v.clamp(0, 100),
            _ => (),
        }
    }
    fn update(&mut self, f: Frame, u: &App) {
        self.last = f.at;
        self.done = f.done;
        u.set_windows_info(f.reading.label().into());
        if self.e != f.state.engine
            || self.retry != f.state.retry
            || self.incident != f.state.incident
        {
            self.e = f.state.engine;
            self.retry = f.state.retry;
            self.incident = f.state.incident;
            self.sync(u);
        }
    }
    fn sync(&self, u: &App) {
        let c = &self.p.curves[self.index];
        let pt = c.points[self.i];
        let y = |p: Point| (c.max - p.y) as f32 / (c.max - c.min) as f32;
        u.set_nodes(list(
            c.points
                .iter()
                .enumerate()
                .map(|(i, &p)| {
                    let n = c.points.get(i + 1).copied().unwrap_or(p);
                    Node {
                        px: p.x as f32 / 100.,
                        py: y(p),
                        nx: n.x as f32 / 100.,
                        ny: y(n),
                    }
                })
                .collect(),
        ));
        u.set_selected(self.i as i32);
        u.set_xx(pt.x);
        u.set_yy(pt.y);
        u.set_lower(c.min);
        u.set_upper(c.max);
        u.set_preview(self.x);
        u.set_result(c.at(self.x as f64).round() as i32);
        u.set_profile(self.index as i32);
        u.set_source(self.p.source as i32);
        u.set_tune(list(self.p.tuning.to_vec()));
        let dirty = self.p != self.saved;
        u.set_dirty(dirty);
        u.set_notice(
            if self.blocked {
                "Perfil ilegible. Guardado bloqueado"
            } else if !self.note.is_empty() {
                &self.note
            } else if dirty {
                "Cambios sin guardar"
            } else {
                "Perfiles locales de prueba"
            }
            .into(),
        );
        let e = &self.e;
        u.set_mode(e.wanted as i32);
        u.set_ac(e.on_ac);
        u.set_manual(self.manual);
        let (phase, msg) = match e.phase {
            Phase::Ready => (0, "Simulación activa".to_owned()),
            Phase::AwaitingRelease => (1, "Esperando liberación".to_owned()),
            Phase::Qualifying(n) => (2, format!("Validando sensores   {n} / 3")),
        };
        u.set_phase(phase);
        u.set_health(msg.into());
        let level = match e.wanted {
            Mode::Automatic => self.p.curves[usize::from(!e.on_ac)]
                .at(self.demand as f64)
                .round() as i32,
            Mode::Manual => self.manual,
            Mode::Firmware => 24,
        };
        u.set_level(level);

        u.set_demand(self.demand);
        let base = self
            .p
            .base_output(58., 51., self.demand as f64, level as f64)
            .round() as i32;
        u.set_base(base);
        u.set_requested(list(e.enabled.to_vec()));
        u.set_pending_check(list(self.retry.iter().map(|v| *v > 0).collect()));
        u.set_can_fault(list(
            (0..4).map(|i| e.active(i) && self.retry[i] == 0).collect(),
        ));
        u.set_statuses(list(
            (0..4)
                .map(|j| match j {
                    3 if !e.enabled[j] => "Control local".into(),
                    _ if !e.enabled[j] => "Inactivo".into(),
                    2 if !e.on_ac => "Espera cargador".into(),
                    2 if !e.active(j) => "En pausa".into(),
                    _ if self.retry[j] > 0 => format!("Sin confirmar · {}", self.retry[j]).into(),
                    3 => format!("PC  ·  {base} / 255").into(),
                    0 => format!("{} / {} W", self.target.pl1, self.target.pl2).into(),
                    1 => "1.800 MHz".into(),
                    _ => "Activo".into(),
                })
                .collect(),
        ));
    }
}
fn snapshot(u: &App, name: &str) -> Result<(), Box<dyn std::error::Error>> {
    let buf = u.window().take_snapshot()?;
    let mut enc = png::Encoder::new(
        io::BufWriter::new(std::fs::File::create(format!("{name}.png"))?),
        buf.width(),
        buf.height(),
    );
    enc.set_color(png::ColorType::Rgba);
    enc.write_header()?.write_image_data(buf.as_bytes())?;
    Ok(())
}
fn display_settings(u: &App, c: &idle::Settings) {
    u.set_deep(c.levels.deep_after as i32);
    u.set_limits(list(
        c.levels
            .target
            .iter()
            .flat_map(|t| [t.pl1, t.pl2, t.efficiency])
            .collect(),
    ));
    u.set_idle_minutes(c.minutes as i32);
    u.set_quiet(c.seconds as i32);
    u.set_games(c.games);
    u.set_media(c.audio);
    u.set_disk(c.disk as i32);
    u.set_cpu_limit(c.cpu);
    u.set_gpu_limit(c.gpu);
    u.set_exceptions(c.apps.as_str().into());
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let verify = std::env::args().any(|a| a == "--verify");
    if verify {
        let folder = std::env::current_dir()?.join(format!(
            "check-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
        ));
        std::fs::create_dir(&folder)?;
        std::env::set_current_dir(folder)?;
        std::panic::set_hook(Box::new(|info| {
            let _ = std::fs::write("verification-error.txt", info.to_string());
        }));
    }
    let path = if verify {
        std::env::current_dir()?.join(format!("test-{}.json", std::process::id()))
    } else {
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA")?)
            .join("VictusFanControl-Lab/alpha16-0/profiles.json")
    };
    let u = App::new()?;
    let texture = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        include_bytes!(concat!(env!("OUT_DIR"), "/fan.rgba")).as_slice(),
        418,
        418,
    );
    u.set_rotor(slint::Image::from_rgba8_premultiplied(texture));
    let editor = u.as_weak();
    u.on_adjust(move |tier, j, value| {
        if !(0..3).contains(&tier) || !(0..3).contains(&j) {
            return;
        }
        let u = editor.unwrap();
        let mut v: Vec<_> = slint::Model::iter(&u.get_limits()).collect();
        let idx = (tier * 3 + j) as usize;
        let (mut min, mut max) = (if j == 2 { 0 } else { 5 }, 100);
        if tier > 0 {
            if j == 2 {
                min = v[idx - 3]
            } else {
                max = v[idx - 3]
            }
        }
        if tier < 2 {
            if j == 2 {
                max = v[idx + 3]
            } else {
                min = v[idx + 3]
            }
        }
        if j == 0 {
            max = max.min(v[idx + 1]);
        }
        if j == 1 {
            min = min.max(v[idx - 1]);
        }
        v[idx] = value.clamp(min, max);
        u.set_limits(list(v));
        u.set_energy_note(if value < min || value > max {
            format!("Rango disponible   {min} – {max}").into()
        } else {
            "Cambios sin guardar".into()
        });
    });
    let lab = Rc::new(RefCell::new(Lab::new(path.clone())));
    lab.borrow().sync(&u);
    use victus_lab::times::Times;
    let time_file = path.with_file_name("thermal.json");
    let (mut stored, locked) = match Times::load(&time_file) {
        Ok(v) => (v, false),
        Err(e) => (Times::default(), e.kind() != io::ErrorKind::NotFound),
    };
    let mut draft_times = stored;
    let delivery = Rc::new(std::cell::Cell::new(None::<(Times, u64)>));
    let pending_delivery = delivery.clone();
    u.set_windows_s(list(stored.seconds.map(|s| s as i32).to_vec()));
    if locked {
        u.set_timing_note("Archivo ilegible · guardado bloqueado".into());
    }
    let editor = u.as_weak();
    let save_path = time_file.clone();
    u.on_timing(move |index, n| {
        let Some(u) = editor.upgrade() else { return };
        let mut message = "Cambios sin guardar";
        match index {
            -1 => draft_times = Times::default(),
            -2 => {
                draft_times = stored;
                message = "Cambios descartados";
            }
            -4 if !locked && u.get_can_send() => {
                if draft_times != stored || Times::load(&save_path).ok() != Some(stored) {
                    u.set_timing_note("Guarda primero los tiempos".into());
                } else if bridge::submit_times(stored).is_ok() {
                    pending_delivery.set(Some((stored, monitor::now())));
                    u.set_timing_note("Esperando al servicio".into());
                } else {
                    u.set_timing_note("No se pudo enviar".into());
                }
                return;
            }
            -3 if !locked => {
                if draft_times.save(&save_path).is_ok() {
                    stored = draft_times;
                    message = "Tiempos guardados";
                } else {
                    message = "No se pudo guardar";
                }
            }
            0..=3 => {
                let i = index as usize;
                let secs = &mut draft_times.seconds;
                let min = if i == 0 { 30 } else { secs[i - 1] };
                let max = if i == 3 { 300 } else { secs[i + 1] };
                secs[i] = n.max(0).cast_unsigned().clamp(min, max);
                if secs[i] as i32 != n {
                    message = "Respeta el orden de los tramos";
                }
            }
            _ => {}
        }
        u.set_windows_s(list(draft_times.seconds.map(|n| n as i32).to_vec()));
        u.set_timing_note(
            if locked {
                "Archivo ilegible · guardado bloqueado"
            } else {
                message
            }
            .into(),
        );
    });
    let local_host = std::env::args().any(|a| a == "--local-host");
    let pending_curves = Rc::new(std::cell::Cell::new(None::<(u64, u64)>));
    let curve_submission = pending_curves.clone();
    let curve_feedback_until = Rc::new(std::cell::Cell::new(0));
    let curve_feedback = curve_feedback_until.clone();
    let native = std::env::args().any(|v| v == "--native");
    u.set_direct_gpu(native);
    let legacy_telemetry = std::env::args().any(|v| v == "--legacy-telemetry");
    let worker = Rc::new(Worker::with_sources(legacy_telemetry)?);
    let timer = slint::Timer::default();
    let l = lab.clone();
    let w = u.as_weak();
    let input = worker.clone();
    let energy_file = path.with_file_name("energy.json");
    let (initial, blocked) = match idle::Settings::load(&energy_file) {
        Ok(c) => (c, false),
        Err(e) => (
            idle::Settings::default(),
            e.kind() != io::ErrorKind::NotFound,
        ),
    };
    display_settings(&u, &initial);
    if blocked {
        u.set_energy_note("Archivo ilegible. Guardado bloqueado".into())
    }
    let saved = Rc::new(RefCell::new(initial));
    let draft = saved.clone();
    let editor = u.as_weak();
    let file = energy_file.clone();
    u.on_energy(move |op| {
        let u = editor.unwrap();
        match op.as_str() {
            "defaults" => {
                display_settings(&u, &idle::Settings::default());
                u.set_energy_note("Cambios sin guardar".into())
            }
            "undo" => {
                display_settings(&u, &draft.borrow());
                u.set_energy_note("Cambios descartados".into())
            }
            "save" => {
                let limits: Vec<_> = slint::Model::iter(&u.get_limits()).collect();
                let c = idle::Settings {
                    levels: idle::Levels {
                        deep_after: u.get_deep() as u64,
                        target: std::array::from_fn(|i| idle::Target {
                            pl1: limits[3 * i],
                            pl2: limits[3 * i + 1],
                            efficiency: limits[3 * i + 2],
                        }),
                    },
                    minutes: u.get_idle_minutes() as u64,
                    seconds: u.get_quiet() as u64,
                    games: u.get_games(),
                    audio: u.get_media(),
                    disk: u.get_disk() as u32,
                    cpu: u.get_cpu_limit(),
                    gpu: u.get_gpu_limit(),
                    apps: u.get_exceptions().trim().to_string(),
                };
                if blocked {
                    u.set_energy_note("Archivo ilegible. Guardado bloqueado".into())
                } else if !c.valid() {
                    u.set_energy_note("Revisa los nombres .exe".into());
                    u.set_subpage(1);
                } else if c.save(&file).is_err() {
                    u.set_energy_note("No se pudo guardar".into())
                } else {
                    *draft.borrow_mut() = c;
                    u.set_energy_note("Preferencias guardadas".into());
                }
            }
            _ => (),
        }
    });
    let feed = bridge::incidents::Feed::start(
        path.with_file_name(if local_host {
            "history-lab.json"
        } else {
            "history.json"
        }),
        !local_host,
    )
    .ok();
    let mut rows: Vec<bridge::incidents::Incident> = Vec::new();
    let mut selected = None;
    let mut next_status = 0;
    let mut own_readings = None;
    let mut windows_ac = None;
    let evidence = legacy_telemetry.then(evidence::channel).flatten();
    let mut due = 0;
    let mut expires = None;
    let mut policy_until = None;
    u.set_observed(list(vec![
        if legacy_telemetry {
            "Esperando lectura".into()
        } else {
            "Sin confirmación directa disponible".into()
        };
        4
    ]));
    u.set_history_note("Historial temporal · almacenamiento no disponible".into());
    let mut applied = None;
    let last = std::cell::Cell::new(live::Live::default());
    let previous = std::cell::Cell::new([-1; 6]);
    let check_stamp = Rc::new(std::cell::Cell::new(0i64));
    let stamp = check_stamp.clone();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(100),
        move || {
            let Some(u) = w.upgrade() else { return };
            if u.get_page()==4 && u.get_evidence(){
                let now=monitor::now();
                if let Some((tx,rx))=&evidence{
                    if now>=due{let _=tx.try_send(());due=now+2000;}
                    if let Ok((at,items,ttl))=rx.try_recv(){
                        if now.saturating_sub(at)<2500{
                            u.set_observed(list(items.into_iter().map(Into::into).collect()));
                            expires=Some(at+3000);policy_until=ttl.map(|n|at+n);
                        }
                    }
                }
                if policy_until.is_some_and(|until|now>=until){
                    let mut items:Vec<_>=slint::Model::iter(&u.get_observed()).collect();
                    if items.len()==4{items[2]="Sin confirmación reciente".into();u.set_observed(list(items));}
                    policy_until=None;
                }
                if expires.is_some_and(|v|now>=v){
                    u.set_observed(list(vec!["Lectura caducada".into();4]));expires=None;
                }
            }
            let requested = energy::Config {
                settings: saved.borrow().clone(),
                inspect: verify || u.get_page() == 6,
                native_gpu: u.get_direct_gpu(),
            };
            if applied.as_ref() != Some(&requested) {
                input.configure(requested.clone());
                applied = Some(requested);
            }
            let mut s = l.borrow_mut();
            if let Some((records,ok))=feed.as_ref().and_then(|v|v.poll()){
                rows=records;
                u.set_history_note(if ok{"Se conservan hasta 100 eventos en este equipo. Los más recientes aparecen primero."}else{"Historial temporal · no se pudo leer o guardar el archivo local."}.into());
                selected=None;
            }
            let key=(u.get_issues(),u.get_history_index());
            if selected!=Some(key){
                let filtered:Vec<_>=rows.iter().filter(|r|!key.0||r.severity()==2).collect();
                let start=(key.1.max(0) as usize).min(filtered.len().saturating_sub(1)/6*6);
                u.set_history_count(filtered.len() as i32);
                u.set_history_index(start as i32);
                u.set_log_rows(list(filtered.iter().skip(start).take(6).map(|r|ui::LogRow{clock:r.clock().into(),part:r.part().into(),detail:r.detail().into(),severity:r.severity()}).collect()));
                selected=Some((key.0,start as i32));
            }
            if (u.get_page() == 0 || u.get_page() == 2 || u.get_page() == 3 || u.get_page()==4 || u.get_page()==5 || verify) && monitor::now() >= next_status {
                next_status = monitor::now() + if u.get_page()==0{1000}else{400};
                let snapshot=bridge::read(!local_host);
                own_readings = snapshot.or_else(||bridge::read_sensors(!local_host));
                let current=monitor::now();
                let can_publish=!verify && !local_host && !s.blocked &&
                    snapshot.is_some_and(|s| s.cpu_load.is_some());
                u.set_can_send_curves(can_publish && pending_curves.get().is_none());
                let applied=snapshot.and_then(|s|s.effective_curve_tag);
                let saved=bridge::curves::CurveSet::from_profiles(&s.saved).ok().map(|item|item.tag());
                if let Some((expected,at))=pending_curves.get(){
                    let done=applied==Some(expected);
                    if done || current.saturating_sub(at)>=12000{
                        pending_curves.set(None);
                        curve_feedback_until.set(current+3500);
                        u.set_curve_service_note(if done {"Curvas recibidas y guardadas por el servicio"} else {"El servicio aún no confirmó el envío"}.into());
                    }
                }else if current>=curve_feedback_until.get() && u.get_page()==2 {
                    let text=if local_host {"Supervisor local · Lee las curvas guardadas"}
                    else if s.blocked {"Archivo local de curvas ilegible"}
                    else if snapshot.is_none() {"Servicio sin conexión"}
                    else if !can_publish {"Esperando estado del servicio"}
                    else if applied.is_some() && applied==saved {"Servicio · Curvas guardadas confirmadas"}
                    else {"Guarda tus cambios y envía las curvas al servicio"};
                    u.set_curve_service_note(text.into());
                }
                if u.get_page()==5 {
                    u.set_can_send(!local_host && !verify && !locked && snapshot.is_some());
                    let applied=snapshot.and_then(|s|s.effective_times);
                    let text=if local_host {"Supervisor local".to_string()}else if snapshot.is_none(){"Servicio sin conexión".into()}else if let Some(Times{seconds:[a,b,c,d]})=applied{
                        format!("Servicio · {a} / {b} / {c} / {d} s")
                    }else{"Servicio · sin tiempos confirmados".into()};
                    u.set_service_times(text.into());
                    if let Some((expected,at))=delivery.get(){
                        let ok=applied==Some(expected);
                        if ok || monitor::now().saturating_sub(at)>=12000 {
                            delivery.set(None);
                            if u.get_timing_note()=="Esperando al servicio"{
                                u.set_timing_note(if ok {"Servicio actualizado"}else{"Sin confirmación"}.into());
                            }
                        }
                    }
                }
                let thermal=snapshot.and_then(|s|s.thermal)
                    .map(|r|r.label()).unwrap_or_else(||"Sin estimación térmica vigente".into());
                u.set_thermal_label(thermal.into());
                let status = snapshot
                    .map(|s| s.label())
                    .unwrap_or_else(|| "Servicio sin conectar".into());
                u.set_host_label(status.into());
            }
            if let Some(f) = input.poll() {
                windows_ac=f.reading.mains;
                let r = &f.energy;
                stamp.set(r.live.stamp);
                last.set(r.live);
                u.set_signal_info(r.signals.as_str().into());
                u.set_idle_info(r.info.as_str().into());
                u.set_source_label(r.source.as_str().into());
                u.set_native_label(if let Some(g) = r.gpu {
                    format!(
                        "NVIDIA   ·   {} °C   ·   {} %   ·   {:.1} W{}",
                        g.temp, g.load, g.watts,g.graphics_mhz.map(|m|format!("   ·   {m} MHz actuales")).unwrap_or_default()
                    )
                    .into()
                } else if u.get_direct_gpu() {
                    "NVIDIA   ·   Esperando GPU o cargador".into()
                } else {
                    "Lectura directa de NVIDIA desactivada".into()
                });
                if let Some(target) = r.target {
                    if target != s.target {
                        s.target = target;
                        s.sync(&u);
                    }
                    u.set_current_target(
                        format!(
                            "{} / {} W    ·    Eficiencia {} %",
                            target.pl1, target.pl2, target.efficiency
                        )
                        .into(),
                    );
                } else {
                    u.set_current_target("Sin aplicar".into())
                }
                s.update(f, &u);
            }
            let at = monitor::now();
            let stale = at.saturating_sub(s.last) > 2500;
            let mut values = if stale {[-1; 6]} else {last.get().visible(at)};
            if let Some(mut readings)=own_readings.filter(|s| at.checked_sub(s.at).is_some_and(|age|age<2500)
                && (s.gpu.is_some() || s.package.is_some() || s.rpm.is_some())){
                if windows_ac != Some(true) || stale { readings.gpu=None; }
                for (value, native) in values.iter_mut().zip(readings.sensor_values(at)) {
                    if let Some(native) = native { *value = native; }
                }
                if let Some(gpu)=readings.gpu.filter(|g|readings.ac==Some(true) && g.valid(at)){
                    values[5]=gpu.load;
                    u.set_native_label(format!("NVIDIA   ·   {} °C   ·   {} %   ·   {:.1} W",gpu.temp,gpu.load,gpu.watts).into());
                } else if !u.get_direct_gpu() {
                    u.set_native_label(match windows_ac {
                        Some(false) => "NVIDIA · Lectura pausada en batería".into(),
                        _ => "NVIDIA · Sin lectura vigente".into(),
                    });
                }
                u.set_source_label(if readings.simulated {"Lectores propios · Simulación"} else {"Lectores propios · Solo lectura"}.into());
            }
            if previous.replace(values) != values {
                let [cpu, gpu, cr, gr, cl, gl] = values;
                u.set_cpu(cpu);
                u.set_gpu(gpu);
                u.set_cpu_rpm(cr);
                u.set_gpu_rpm(gr);
                u.set_cpu_use(cl);
                u.set_gpu_use(gl);
            }
            u.set_stalled(stale);
            if stale {
                u.set_windows_info("Windows   /   Lectura caducada".into());
                u.set_source_label("Sin lecturas recientes".into());
                u.set_idle_info("Motor sin respuesta".into());
                u.set_current_target("Sin confirmar".into());
                u.set_native_label("NVIDIA   /   Sin datos recientes".into());
            }
        },
    );
    let l = lab.clone();
    let w = u.as_weak();
    u.on_command(move |k, v| {
        let u = w.unwrap();
        let mut s = l.borrow_mut();
        if k == "send-curves" {
            if !u.get_can_send_curves() || s.p != s.saved || s.blocked {
                return;
            }
            match bridge::curves::submit(true, &s.saved) {
                Ok(tag) => {
                    curve_submission.set(Some((tag, monitor::now())));
                    u.set_can_send_curves(false);
                    u.set_curve_service_note("Esperando confirmación del servicio".into());
                }
                Err(error) => {
                    curve_feedback.set(monitor::now() + 3500);
                    u.set_curve_service_note(
                        if error.kind() == io::ErrorKind::WouldBlock {
                            "El servicio está procesando otro envío"
                        } else {
                            "No se pudieron enviar las curvas"
                        }
                        .into(),
                    );
                }
            }
            return;
        }
        let action = match k.as_str() {
            "mode" if (0..3).contains(&v) => Some(Action::Mode(
                [Mode::Automatic, Mode::Manual, Mode::Firmware][v as usize],
            )),
            "toggle" => Some(Action::Toggle(v as usize)),
            "interrupt" => Some(Action::Loss),
            "receipt" => Some(Action::Receipt),
            "sample" => Some(Action::Sample(v == 1)),
            "ac" => Some(Action::Ac(v == 0)),
            "fault" => Some(Action::Fault(v as usize)),
            "confirm" if (0..4).contains(&v) => {
                victus_lab::runtime::Readback::simulated_ok(v as usize)
                    .map(|r| Action::Confirm(v as usize, s.incident[v as usize], r))
            }
            _ => None,
        };
        if let Some(a) = action {
            if !worker.send(a, s.e.generation) {
                u.set_stalled(true);
                return;
            }
            if verify {
                let done = s.done;
                let start = std::time::Instant::now();
                while s.done == done {
                    assert!(start.elapsed() < Duration::from_secs(2));
                    if let Some(f) = worker.poll() {
                        s.update(f, &u)
                    } else {
                        std::thread::sleep(Duration::from_millis(1))
                    }
                }
            }
            return;
        }
        s.command(k.as_str(), v);
        if k == "preview" {
            u.set_preview(s.x);
            u.set_result(s.p.curves[s.index].at(s.x as f64).round() as i32);
        } else {
            s.sync(&u);
        }
    });
    let l = lab.clone();
    let w = u.as_weak();
    u.on_point(move |x, y| {
        let mut s = l.borrow_mut();
        let (i, j) = (s.index, s.i);
        s.p.curves[i].set(j, x, y);
        s.note.clear();
        s.sync(&w.unwrap())
    });
    let w = u.as_weak();
    u.on_param(move |i, v| {
        let mut s = lab.borrow_mut();
        if let Some(&(a, b)) = BOUNDS.get(i as usize) {
            s.p.tuning[i as usize] = v.clamp(a, b);
            s.note.clear();
            s.sync(&w.unwrap())
        }
    });
    if verify {
        u.show()?;
        let cmd = |k: &str, v| u.invoke_command(k.into(), v);
        snapshot(&u, "Inicio")?;
        u.set_page(2);
        for (index, demand, level) in [(0, 41, 31), (1, 36, 18)] {
            cmd("profile", index);
            cmd("nearest", demand);
            u.invoke_point(demand, level);
            assert_eq!(u.get_yy(), level);
            cmd("save", 0);
            assert!(
                Profiles::load(&path)?.curves[index as usize]
                    .points
                    .iter()
                    .any(|pt| pt.x == demand && pt.y == level)
            );
        }
        cmd("profile", 2);
        cmd("nearest", 50);
        u.invoke_point(53, 142);
        assert_eq!(u.get_yy(), 142);
        cmd("add", 0);
        cmd("remove", 0);
        cmd("save", 0);
        assert_eq!(Profiles::load(&path)?.curves[2].points[2].y, 142);
        cmd("reset", 0);
        cmd("discard", 0);
        cmd("nearest", 53);
        assert_eq!(u.get_xx(), 53);
        snapshot(&u, "Base")?;
        u.set_advanced(true);
        u.invoke_param(0, 135);
        assert!(u.get_dirty());
        cmd("discard", 0);
        snapshot(&u, "Respuesta")?;
        u.set_advanced(false);
        cmd("source", 3);
        snapshot(&u, "Fija")?;
        cmd("fixed", 0);
        assert_eq!(u.get_base(), 0);
        cmd("discard", 0);
        u.set_page(4);
        u.set_history(false);
        u.set_evidence(true);
        u.set_observed(list(vec!["Sin confirmación directa disponible".into(); 4]));
        snapshot(&u, "Confirmaciones")?;
        u.set_evidence(false);
        cmd("fault", 3);
        snapshot(&u, "Reintento")?;
        cmd("confirm", 3);
        cmd("interrupt", 0);
        u.set_page(0);
        snapshot(&u, "Pausa")?;
        u.set_page(4);
        cmd("receipt", 0);
        cmd("sample", 1);
        snapshot(&u, "Recuperacion")?;
        for _ in 0..2 {
            cmd("sample", 1)
        }
        assert_eq!(u.get_phase(), 0);
        for (i, n) in [(1, "Controles"), (3, "Dispositivos"), (5, "Ajustes")] {
            u.set_page(i);
            snapshot(&u, n)?;
        }
        u.invoke_timing(1, 250);
        u.invoke_timing(-3, 0);
        assert_eq!(Times::load(&time_file)?.seconds, [60, 180, 180, 300]);
        u.invoke_timing(-1, 0);
        u.invoke_timing(-2, 0);
        assert_eq!(slint::Model::row_data(&u.get_windows_s(), 1), Some(180));
        std::fs::remove_file(time_file)?;
        std::fs::remove_file(path)?;
        u.set_idle_minutes(5);
        u.invoke_adjust(0, 0, 99);
        u.invoke_adjust(2, 2, 0);
        u.set_deep(20);
        assert_eq!(slint::Model::row_data(&u.get_limits(), 0), Some(60));
        assert_eq!(slint::Model::row_data(&u.get_limits(), 8), Some(65));
        u.invoke_adjust(0, 0, 35);
        u.invoke_adjust(2, 2, 90);
        u.set_exceptions("bad/path.exe".into());
        u.invoke_energy("save".into());
        assert!(!energy_file.exists());
        let own_name = std::env::current_exe()?
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        u.set_exceptions(own_name.into());
        u.invoke_energy("save".into());
        assert_eq!(idle::Settings::load(&energy_file)?.minutes, 5);
        u.invoke_energy("defaults".into());
        assert_eq!(u.get_idle_minutes(), 0);
        u.invoke_energy("undo".into());
        assert_eq!(u.get_idle_minutes(), 5);
        assert_eq!(u.get_deep(), 20);
        u.set_subpage(0);
        std::fs::remove_file(energy_file)?;
        u.set_page(0);
        let weak = u.as_weak();
        slint::Timer::single_shot(Duration::from_secs(4), move || {
            let ui = weak.unwrap();
            snapshot(&ui, "Sensores").unwrap();
            std::fs::write("stamp.txt", check_stamp.get().to_string()).unwrap();
            std::fs::write(
                "sensors.txt",
                format!(
                    "{} {} {} {} {} {}",
                    ui.get_cpu(),
                    ui.get_gpu(),
                    ui.get_cpu_rpm(),
                    ui.get_gpu_rpm(),
                    ui.get_cpu_use(),
                    ui.get_gpu_use()
                ),
            )
            .unwrap();
            ui.set_page(4);
            snapshot(&ui, "Lectura").unwrap();
            ui.set_page(3);
            snapshot(&ui, "Proveedores").unwrap();
            std::fs::write("host.txt", ui.get_host_label().as_str()).unwrap();
            std::fs::write("native.txt", ui.get_native_label().as_str()).unwrap();
            std::fs::write("windows.txt", ui.get_windows_info().as_str()).unwrap();
            ui.set_page(2);
            let t = ui.as_weak();
            let timer = slint::Timer::default();
            timer.start(
                slint::TimerMode::Repeated,
                Duration::from_millis(33),
                move || {
                    if let Some(u) = t.upgrade() {
                        u.invoke_command("preview".into(), (u.get_preview() + 1) % 101);
                    }
                },
            );
            slint::Timer::single_shot(Duration::from_millis(3900), move || timer.stop());
        });
        let check = u.as_weak();
        slint::Timer::single_shot(Duration::from_secs(10), move || {
            let app = check.unwrap();
            app.set_page(4);
            assert!(!app.get_stalled());
            assert_eq!(app.get_phase(), 0);
            assert_eq!(slint::Model::row_data(&app.get_can_fault(), 3), Some(true));
            snapshot(&app, "Recuperada").unwrap();
            app.set_history(true);
            std::fs::write("diagnostico.txt", app.get_host_label().as_str()).unwrap();
            snapshot(&app, "Historial").unwrap();
            app.set_issues(true);
            let filtered = app.as_weak();
            slint::Timer::single_shot(Duration::from_millis(300), move || {
                if let Some(u) = filtered.upgrade() {
                    std::fs::write("filtrados.txt", u.get_history_count().to_string()).unwrap();
                }
            });
            std::fs::write("historial.txt", app.get_history_count().to_string()).unwrap();
            app.set_page(6);
            snapshot(&app, "Reposo").unwrap();
            app.set_subpage(1);
            snapshot(&app, "Umbrales").unwrap();
            app.set_subpage(2);
            app.set_target(1);
            snapshot(&app, "Perfiles").unwrap();
            std::fs::write("signals.txt", app.get_signal_info().as_str()).unwrap();
            if std::env::args().any(|v| v == "--sustain") {
                app.set_page(0);
                slint::Timer::single_shot(Duration::from_secs(30), || {
                    slint::quit_event_loop().unwrap()
                });
            } else {
                slint::Timer::single_shot(Duration::from_millis(650), || {
                    slint::quit_event_loop().unwrap()
                });
            }
        });
    }
    u.run()?;
    Ok(())
}
fn main() {
    if std::env::args().any(|a| a == "--nvml-reader") {
        if gpu::helper().is_err() {
            std::process::exit(2)
        }
        return;
    }

    if let Err(e) = run() {
        if std::env::args().any(|a| a == "--verify") {
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open("verification-error.txt")
                .and_then(|mut f| std::io::Write::write_all(&mut f, format!("{e:?}").as_bytes()));
        }
        std::process::exit(1);
    }
}
