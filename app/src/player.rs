//! Player simples: toca as faixas já baixadas com o `ffplay` (vem com o
//! ffmpeg), sem janela. Pausa com SIGSTOP/SIGCONT (no Windows, encerra e
//! reabre na mesma posição); avançar/voltar reinicia o ffplay na posição pedida.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Instant;

/// O que está tocando.
#[derive(Clone)]
pub struct Now {
    /// Posição da faixa na lista da tarefa.
    pub index: usize,
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub cover: Option<String>,
    /// Duração real do arquivo, em segundos.
    pub duration: f64,
}

pub struct Player {
    child: Option<Child>,
    pub now: Option<Now>,
    /// Posição em que o ffplay atual começou.
    offset: f64,
    started: Instant,
    paused_at: Option<Instant>,
    /// Tempo total pausado desde `started`.
    paused_for: f64,
    /// 0 a 100.
    pub volume: u8,
    pub error: Option<String>,
}

impl Default for Player {
    fn default() -> Self {
        Self {
            child: None,
            now: None,
            offset: 0.0,
            started: Instant::now(),
            paused_at: None,
            paused_for: 0.0,
            volume: 80,
            error: None,
        }
    }
}

/// Duração do arquivo pelas propriedades do áudio.
pub fn file_duration(path: &std::path::Path) -> Option<f64> {
    use lofty::prelude::AudioFile;
    let f = lofty::read_from_path(path).ok()?;
    Some(f.properties().duration().as_secs_f64())
}

impl Player {
    pub fn play(&mut self, now: Now, from: f64) {
        self.kill();
        self.error = None;
        let from = from.clamp(0.0, (now.duration - 1.0).max(0.0));
        let mut cmd = Command::new("ffplay");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // sem console
        }
        let spawned = cmd
            .args(["-nodisp", "-autoexit", "-hide_banner", "-loglevel", "error"])
            .args(["-volume", &self.volume.to_string()])
            .args(["-ss", &format!("{from:.2}")])
            .arg(&now.path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match spawned {
            Ok(child) => {
                self.child = Some(child);
                self.offset = from;
                self.started = Instant::now();
                self.paused_at = None;
                self.paused_for = 0.0;
                self.now = Some(now);
            }
            Err(e) => {
                self.error = Some(format!("não consegui tocar (ffplay): {e}"));
                self.now = None;
            }
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    pub fn is_active(&self) -> bool {
        self.child.is_some()
    }

    fn signal(&self, sig: &str) {
        if let Some(c) = &self.child {
            self.signal_child(c, sig);
        }
    }

    /// No Windows não há SIGSTOP: pausar encerra o ffplay e continuar abre
    /// de novo na mesma posição.
    #[cfg(windows)]
    pub fn toggle_pause(&mut self) {
        match self.paused_at {
            Some(_) => {
                let pos = self.position();
                if let Some(now) = self.now.clone() {
                    self.play(now, pos);
                }
            }
            None => {
                if let Some(c) = &mut self.child {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                self.paused_at = Some(Instant::now());
            }
        }
    }

    #[cfg(not(windows))]
    pub fn toggle_pause(&mut self) {
        match self.paused_at.take() {
            Some(t) => {
                self.paused_for += t.elapsed().as_secs_f64();
                self.signal("-CONT");
            }
            None => {
                self.signal("-STOP");
                self.paused_at = Some(Instant::now());
            }
        }
    }

    /// Posição atual em segundos.
    pub fn position(&self) -> f64 {
        if self.child.is_none() {
            return 0.0;
        }
        let paused_now = self.paused_at.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
        let p = self.offset + self.started.elapsed().as_secs_f64() - self.paused_for - paused_now;
        let max = self.now.as_ref().map(|n| n.duration).unwrap_or(p);
        p.clamp(0.0, max)
    }

    pub fn seek(&mut self, to: f64) {
        if let Some(now) = self.now.clone() {
            let was_paused = self.is_paused();
            self.play(now, to);
            if was_paused {
                self.toggle_pause();
            }
        }
    }

    /// Muda o volume (reinicia o ffplay na mesma posição).
    pub fn set_volume(&mut self, v: u8) {
        self.volume = v;
        if self.child.is_some() {
            let pos = self.position();
            self.seek(pos);
        }
    }

    /// A faixa terminou sozinha? (então o chamador avança para a próxima)
    pub fn finished(&mut self) -> bool {
        let Some(c) = &mut self.child else { return false };
        if self.paused_at.is_some() {
            return false;
        }
        match c.try_wait() {
            Ok(Some(_)) => {
                self.child = None;
                true
            }
            _ => false,
        }
    }

    fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            if self.paused_at.is_some() {
                self.signal_child(&c, "-CONT");
            }
            let _ = c.kill();
            let _ = c.wait();
        }
        self.paused_at = None;
    }

    fn signal_child(&self, c: &Child, sig: &str) {
        #[cfg(unix)]
        let _ = Command::new("kill").args([sig, &c.id().to_string()]).status();
        #[cfg(not(unix))]
        let _ = (c, sig);
    }

    pub fn stop(&mut self) {
        self.kill();
        self.now = None;
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.kill();
    }
}

/// "3:07"
pub fn mmss(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}
