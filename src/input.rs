use anyhow::Result;
use crossbeam_channel::{unbounded, Receiver, Sender};
use crossterm::event::{self, Event, Event::Key, KeyEventKind};
use std::{
	sync::{
		atomic::{AtomicBool, Ordering},
		Arc, Condvar, Mutex,
	},
	thread,
	time::Duration,
};

static FAST_POLL_DURATION: Duration = Duration::from_millis(50);
static IDLE_POLL_DURATION: Duration = Duration::from_millis(250);

///
#[derive(Clone, Copy, Debug)]
pub enum InputState {
	Paused,
	Polling,
}

///
#[derive(Clone, Debug)]
pub enum InputEvent {
	Input(Event),
	State(InputState),
}

///
#[derive(Clone)]
pub struct Input {
	desired_state: Arc<(Mutex<bool>, Condvar)>,
	current_state: Arc<AtomicBool>,
	receiver: Receiver<InputEvent>,
	aborted: Arc<AtomicBool>,
}

impl Input {
	///
	pub fn new() -> Self {
		let (tx, rx) = unbounded();

		let desired_state =
			Arc::new((Mutex::new(true), Condvar::new()));
		let current_state = Arc::new(AtomicBool::new(true));
		let aborted = Arc::new(AtomicBool::new(false));

		let arc_desired = Arc::clone(&desired_state);
		let arc_current = Arc::clone(&current_state);
		let arc_aborted = Arc::clone(&aborted);

		thread::spawn(move || {
			if let Err(e) =
				Self::input_loop(&arc_desired, &arc_current, &tx)
			{
				log::error!("input thread error: {e}");
				arc_aborted.store(true, Ordering::SeqCst);
			}
		});

		Self {
			receiver: rx,
			desired_state,
			current_state,
			aborted,
		}
	}

	///
	pub fn receiver(&self) -> Receiver<InputEvent> {
		self.receiver.clone()
	}

	///
	pub fn set_polling(&self, enabled: bool) {
		if let Ok(mut guard) = self.desired_state.0.lock() {
			*guard = enabled;
			self.desired_state.1.notify_all();
		}
	}

	fn shall_poll(&self) -> bool {
		self.desired_state
			.0
			.lock()
			.map_or(true, |guard| *guard)
	}

	///
	pub fn is_state_changing(&self) -> bool {
		self.shall_poll()
			!= self.current_state.load(Ordering::Acquire)
	}

	pub fn is_aborted(&self) -> bool {
		self.aborted.load(Ordering::SeqCst)
	}

	fn poll(dur: Duration) -> anyhow::Result<Option<Event>> {
		if event::poll(dur)? {
			Ok(Some(event::read()?))
		} else {
			Ok(None)
		}
	}

	fn input_loop(
		arc_desired: &Arc<(Mutex<bool>, Condvar)>,
		arc_current: &Arc<AtomicBool>,
		tx: &Sender<InputEvent>,
	) -> Result<()> {
		let mut poll_duration = IDLE_POLL_DURATION;
		loop {
			let desired = arc_desired
				.0
				.lock()
				.map_or(true, |guard| *guard);

			if desired {
				if !arc_current.load(Ordering::Acquire) {
					log::info!("input polling resumed");
					tx.send(InputEvent::State(InputState::Polling))?;
				}
				arc_current.store(true, Ordering::Release);

				if let Some(e) = Self::poll(poll_duration)? {
					// Windows sends key release too; ignore release while
					// preserving key repeat for terminals that emit it.
					if let Key(key) = e {
						if !matches!(
							key.kind,
							KeyEventKind::Press | KeyEventKind::Repeat
						) {
							continue;
						}
					}

					tx.send(InputEvent::Input(e))?;
					poll_duration = FAST_POLL_DURATION;
				} else {
					poll_duration = IDLE_POLL_DURATION;
				}
			} else {
				if arc_current.load(Ordering::Acquire) {
					log::info!("input polling suspended");
					tx.send(InputEvent::State(InputState::Paused))?;
				}

				arc_current.store(false, Ordering::Release);

				if let Ok(mut guard) = arc_desired.0.lock() {
					while !*guard {
						guard = match arc_desired.1.wait(guard) {
							Ok(g) => g,
							Err(poisoned) => poisoned.into_inner(),
						};
					}
				}
			}
		}
	}
}
