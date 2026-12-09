use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use client_core::{Command, State};
use model::{Id, Message, ReactionEmoji};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
const REACT_PACE_MS: u64 = 280;
const TOAST_TTL_SECS: u64 = 3;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HackerConfig {
	pub hide_muted: bool,
	pub hide_members: bool,
	pub rtl_arabic: bool,
	pub save_deleted_edited: bool,
	pub react_word: String,
}

impl Default for HackerConfig {
	fn default() -> Self {
		Self {
			hide_muted: !cfg!(test),
			hide_members: !cfg!(test),
			rtl_arabic: true,
			save_deleted_edited: !cfg!(test),
			react_word: "DONE".to_owned(),
		}
	}
}

#[derive(Clone, Debug)]
pub struct WordReactPopover {
	pub message_id: Id,
	pub anchor: egui::Pos2,
	pub input: String,
	pub just_opened: bool,
}

pub struct HackerState {
	pub config: HackerConfig,
	pub picked_msgs: BTreeSet<Id>,
	pub last_picked_msg: Option<Id>,
	pub dock_open: bool,
	pub word_react_popover: Option<WordReactPopover>,
	pub edit_history: HashMap<Id, Vec<String>>,
	seen_messages: HashMap<Id, String>,
	react_queue: VecDeque<(Id, String, Instant)>,
	toast: Option<(String, Instant)>,
	loaded: bool,
}

impl Default for HackerState {
	fn default() -> Self {
		Self::new()
	}
}

impl HackerState {
	pub fn new() -> Self {
		let mut state = Self {
			config: HackerConfig::default(),
			picked_msgs: BTreeSet::new(),
			last_picked_msg: None,
			dock_open: false,
			word_react_popover: None,
			edit_history: HashMap::new(),
			seen_messages: HashMap::new(),
			react_queue: VecDeque::new(),
			toast: None,
			loaded: false,
		};
		state.load_config();
		state
	}

	fn config_path() -> Option<PathBuf> {
		let base = std::env::var_os("XDG_CONFIG_HOME")
			.map(PathBuf::from)
			.or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
		Some(base.join("serein").join("discord-hacker.json"))
	}

	fn edits_path() -> Option<PathBuf> {
		let base = std::env::var_os("XDG_CONFIG_HOME")
			.map(PathBuf::from)
			.or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
		Some(base.join("serein").join("discord-hacker-edits.json"))
	}

	pub fn load_config(&mut self) {
		if self.loaded {
			return;
		}
		self.loaded = true;
		if let Some(path) = Self::config_path()
			&& let Ok(bytes) = std::fs::read(&path)
			&& let Ok(cfg) = serde_json::from_slice::<HackerConfig>(&bytes)
		{
			self.config = cfg;
		}
		if let Some(path) = Self::edits_path()
			&& let Ok(bytes) = std::fs::read(&path)
			&& let Ok(edits) = serde_json::from_slice::<HashMap<u64, Vec<String>>>(&bytes)
		{
			self.edit_history = edits.into_iter().map(|(k, v)| (Id(k), v)).collect();
		}
	}

	fn save_edits(&self) {
		let Some(path) = Self::edits_path() else {
			return;
		};
		if let Some(parent) = path.parent() {
			let _ = std::fs::create_dir_all(parent);
		}
		let map: HashMap<u64, &Vec<String>> =
			self.edit_history.iter().map(|(k, v)| (k.0, v)).collect();
		if let Ok(json) = serde_json::to_vec(&map) {
			let _ = std::fs::write(&path, json);
		}
	}

	pub fn record_message_snapshots(&mut self, state: &State) {
		if !self.config.save_deleted_edited {
			return;
		}
		let mut changed = false;
		for msg in state.timeline.iter() {
			if msg.content.is_empty() {
				continue;
			}
			if let Some(prev) = self.seen_messages.get_mut(&msg.id) {
				if *prev != msg.content {
					let entry = self.edit_history.entry(msg.id).or_default();
					if entry.last().is_none_or(|last| last != prev) {
						entry.push(prev.clone());
						changed = true;
					}
					*prev = msg.content.clone();
				}
			} else {
				self.seen_messages.insert(msg.id, msg.content.clone());
			}
		}
		if changed {
			self.save_edits();
		}
	}

	pub fn save_config(&self) {
		let Some(path) = Self::config_path() else {
			return;
		};
		if let Some(parent) = path.parent() {
			let _ = std::fs::create_dir_all(parent);
		}
		if let Ok(json) = serde_json::to_vec_pretty(&self.config) {
			let _ = std::fs::write(&path, json);
		}
	}

	pub fn set_toast(&mut self, msg: impl Into<String>) {
		self.toast = Some((msg.into(), Instant::now() + Duration::from_secs(TOAST_TTL_SECS)));
	}

	pub fn active_toast(&mut self) -> Option<&str> {
		if let Some((_, expires)) = self.toast
			&& Instant::now() >= expires
		{
			self.toast = None;
		}
		self.toast.as_ref().map(|(s, _)| s.as_str())
	}

	/// Toggle or Shift-range select a message in the current channel's loaded timeline.
	pub fn toggle_pick(&mut self, msg_id: Id, shift: bool, ordered_ids: &[Id]) {
		if shift
			&& let Some(anchor) = self.last_picked_msg
			&& let (Some(a), Some(b)) = (
				ordered_ids.iter().position(|&id| id == anchor),
				ordered_ids.iter().position(|&id| id == msg_id),
			) {
			let (start, end) = if a <= b { (a, b) } else { (b, a) };
			for &id in &ordered_ids[start..=end] {
				self.picked_msgs.insert(id);
			}
		} else if !self.picked_msgs.remove(&msg_id) {
			self.picked_msgs.insert(msg_id);
		}
		self.last_picked_msg = Some(msg_id);
	}

	/// Queue sequential emoji reactions for a word on `message_id`.
	pub fn enqueue_word_react(&mut self, message_id: Id, word: &str) -> usize {
		let emojis = word_to_reaction_emojis(word);
		if emojis.is_empty() {
			self.set_toast("No mappable characters in word");
			return 0;
		}
		let mut next_at = self
			.react_queue
			.back()
			.map_or_else(Instant::now, |(_, _, t)| *t + Duration::from_millis(REACT_PACE_MS));
		let count = emojis.len();
		for emoji in emojis {
			self.react_queue.push_back((message_id, emoji, next_at));
			next_at += Duration::from_millis(REACT_PACE_MS);
		}
		self.set_toast(format!("Reacting with {count} emoji(s)…"));
		count
	}

	/// Drain due reactions into `commands` without blocking the UI thread.
	pub fn drain_react_queue(
		&mut self,
		ctx: &egui::Context,
		state: &mut State,
		commands: &mut Vec<Command>,
	) {
		let now = Instant::now();
		while let Some((_, _, due)) = self.react_queue.front() {
			if *due > now {
				break;
			}
			if let Some((msg_id, emoji_name, _)) = self.react_queue.pop_front() {
				let already_reacted = state
					.timeline
					.get(msg_id)
					.and_then(|m| m.reactions.as_ref())
					.is_some_and(|list| {
						list.iter()
							.any(|r| r.me && r.emoji.name.as_deref() == Some(emoji_name.as_str()))
					});
				if !already_reacted {
					let emoji = ReactionEmoji {
						id: None,
						name: Some(emoji_name),
					};
					if let Some(cmd) = state.prepare_reaction(msg_id, emoji) {
						commands.push(cmd);
					}
				}
			}
		}
		if let Some((_, _, next_due)) = self.react_queue.front() {
			let wait = next_due.saturating_duration_since(now);
			ctx.request_repaint_after(wait.min(Duration::from_millis(250)));
		}
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExportMessage {
	pub id: String,
	pub author: String,
	pub time: String,
	pub link: String,
	pub reply_to: Option<String>,
	pub reactions: Vec<String>,
	pub attachments: Vec<String>,
	pub content: String,
}

pub fn snowflake_iso_utc(id: Id) -> String {
	let ms = (id.0 >> 22).saturating_add(DISCORD_EPOCH_MS);
	let nanos = i128::from(ms) * 1_000_000;
	OffsetDateTime::from_unix_timestamp_nanos(nanos)
		.ok()
		.and_then(|dt| dt.format(&Rfc3339).ok())
		.unwrap_or_else(|| id.to_string())
}

pub fn export_message_from(state: &State, msg: &Message) -> ExportMessage {
	let author = msg
		.author_nick
		.as_deref()
		.filter(|s| !s.is_empty())
		.unwrap_or(&msg.author.name)
		.to_owned();
	let link = state
		.channel(msg.channel)
		.and_then(|ch| crate::markdown::discord_url(ch, Some(msg.id)))
		.unwrap_or_else(|| format!("https://discord.com/channels/@me/{}/{}", msg.channel.0, msg.id.0));
	let reactions = msg
		.reactions
		.as_deref()
		.unwrap_or(&[])
		.iter()
		.map(|r| format!("{}:{}", r.emoji.label(), r.count))
		.collect();
	let attachments = msg
		.attachments
		.iter()
		.map(|a| a.media.url.as_deref().unwrap_or(&a.filename).to_owned())
		.collect();
	ExportMessage {
		id: msg.id.to_string(),
		author,
		time: snowflake_iso_utc(msg.id),
		link,
		reply_to: msg.reply_to.map(|id| id.to_string()),
		reactions,
		attachments,
		content: msg.content.clone(),
	}
}

/// Collect selected messages (or all loaded messages in the active channel if none selected)
/// in chronological order (sorted by Discord Snowflake ID).
pub fn collect_export_messages(state: &State, picked: &BTreeSet<Id>) -> Vec<ExportMessage> {
	let Some(channel) = state.selected else {
		return Vec::new();
	};
	let mut msgs: Vec<&Message> = if picked.is_empty() {
		state
			.timeline
			.iter()
			.filter(|m| m.channel == channel)
			.collect()
	} else {
		picked
			.iter()
			.filter_map(|&id| state.timeline.get(id))
			.filter(|m| m.channel == channel)
			.collect()
	};
	msgs.sort_unstable_by_key(|m| m.id.0);
	msgs.into_iter()
		.map(|m| export_message_from(state, m))
		.collect()
}

pub fn copy_messages_to_clipboard(
	ctx: &egui::Context,
	state: &State,
	hacker: &mut HackerState,
	format: ExportFormat,
) -> usize {
	let items = collect_export_messages(state, &hacker.picked_msgs);
	if items.is_empty() {
		hacker.set_toast("No messages to copy");
		return 0;
	}
	let text = match format {
		ExportFormat::Toon => serialize_toon(&items),
		ExportFormat::Json => serialize_json(&items),
		ExportFormat::Markdown => format_markdown(&items),
	};
	ctx.copy_text(text);
	hacker.set_toast(format!("Copied {} message(s) as {}", items.len(), format.label()));
	items.len()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
	Toon,
	Json,
	Markdown,
}

impl ExportFormat {
	pub fn label(self) -> &'static str {
		match self {
			Self::Toon => "TOON",
			Self::Json => "JSON",
			Self::Markdown => "MD",
		}
	}
}

fn quote_toon(value: &str) -> String {
	let needs_quotes = value.is_empty()
		|| value.contains([',', '"', '\n', '\r'])
		|| value.starts_with(' ')
		|| value.ends_with(' ');
	if !needs_quotes {
		return value.to_owned();
	}
	let mut out = String::with_capacity(value.len() + 2);
	out.push('"');
	for ch in value.chars() {
		match ch {
			'"' => out.push_str("\\\""),
			'\\' => out.push_str("\\\\"),
			'\n' => out.push_str("\\n"),
			'\r' => out.push_str("\\r"),
			_ => out.push(ch),
		}
	}
	out.push('"');
	out
}

pub fn serialize_toon(messages: &[ExportMessage]) -> String {
	let mut out = format!(
		"[{}]{{id,author,time,link,reply_to,reactions,attachments,content}}:\n",
		messages.len()
	);
	for m in messages {
		let reply = m.reply_to.as_deref().unwrap_or("null");
		let reactions = if m.reactions.is_empty() {
			"null".to_owned()
		} else {
			quote_toon(&m.reactions.join(" | "))
		};
		let attachments = if m.attachments.is_empty() {
			"null".to_owned()
		} else {
			quote_toon(&m.attachments.join(" | "))
		};
		out.push_str(&format!(
			"{},{},{},{},{},{},{},{}\n",
			quote_toon(&m.id),
			quote_toon(&m.author),
			quote_toon(&m.time),
			quote_toon(&m.link),
			quote_toon(reply),
			reactions,
			attachments,
			quote_toon(&m.content),
		));
	}
	out
}

pub fn serialize_json(messages: &[ExportMessage]) -> String {
	serde_json::to_string_pretty(messages).unwrap_or_else(|_| "[]".to_owned())
}

pub fn format_markdown(messages: &[ExportMessage]) -> String {
	let mut out = String::new();
	for (i, m) in messages.iter().enumerate() {
		if i > 0 {
			out.push_str("\n---\n\n");
		}
		out.push_str(&format!("**{}** ({})\n", m.author, m.time));
		if let Some(reply) = &m.reply_to {
			out.push_str(&format!("> Reply to `{reply}`\n"));
		}
		if !m.content.is_empty() {
			out.push_str(&m.content);
			out.push('\n');
		}
		if !m.attachments.is_empty() {
			for url in &m.attachments {
				out.push_str(&format!("- Attachment: {url}\n"));
			}
		}
		if !m.reactions.is_empty() {
			out.push_str(&format!("Reactions: {}\n", m.reactions.join(", ")));
		}
	}
	out
}

fn char_emoji_candidates(ch: char) -> Vec<&'static str> {
	let mapped = match ch {
		'\u{0660}' => '0',
		'\u{0661}' => '1',
		'\u{0662}' => '2',
		'\u{0663}' => '3',
		'\u{0664}' => '4',
		'\u{0665}' => '5',
		'\u{0666}' => '6',
		'\u{0667}' => '7',
		'\u{0668}' => '8',
		'\u{0669}' => '9',
		other => other.to_ascii_uppercase(),
	};
	match mapped {
		'A' => vec!["🇦", "🅰️", "🔺", "🔼"],
		'B' => vec!["🇧", "🅱️"],
		'C' => vec!["🇨", "©️", "🌙"],
		'D' => vec!["🇩"],
		'E' => vec!["🇪", "3️⃣", "📧"],
		'F' => vec!["🇫"],
		'G' => vec!["🇬", "6️⃣"],
		'H' => vec!["🇭", "♓"],
		'I' => vec!["🇮", "ℹ️", "1️⃣", "❗"],
		'J' => vec!["🇯"],
		'K' => vec!["🇰"],
		'L' => vec!["🇱", "💪"],
		'M' => vec!["🇲", "Ⓜ️", "♏"],
		'N' => vec!["🇳", "♑"],
		'O' => vec!["🇴", "🅾️", "0️⃣", "⭕", "🔵", "🟣", "🟠"],
		'P' => vec!["🇵", "🅿️"],
		'Q' => vec!["🇶"],
		'R' => vec!["🇷", "®️"],
		'S' => vec!["🇸", "5️⃣", "💲", "⚡"],
		'T' => vec!["🇹", "7️⃣", "✝️"],
		'U' => vec!["🇺"],
		'V' => vec!["🇻", "✌️"],
		'W' => vec!["🇼"],
		'X' => vec!["🇽", "❌", "✖️"],
		'Y' => vec!["🇾"],
		'Z' => vec!["🇿", "2️⃣", "💤"],
		'0' => vec!["0️⃣", "⭕", "🅾️", "🇴"],
		'1' => vec!["1️⃣", "☝️", "❗", "🇮"],
		'2' => vec!["2️⃣", "✌️"],
		'3' => vec!["3️⃣", "🇪"],
		'4' => vec!["4️⃣", "🍀"],
		'5' => vec!["5️⃣", "🇸"],
		'6' => vec!["6️⃣", "🇬"],
		'7' => vec!["7️⃣", "🇹"],
		'8' => vec!["8️⃣", "🎱", "♾️"],
		'9' => vec!["9️⃣", "🎈"],
		'!' => vec!["❗", "❕", "‼️"],
		'?' => vec!["❓", "❔", "⁉️"],
		'+' => vec!["➕"],
		'-' => vec!["➖"],
		_ => Vec::new(),
	}
}

/// Convert any text word into unique Discord reaction emojis (blue regional indicators first,
/// with visual fallbacks for repeated letters/digits).
pub fn word_to_reaction_emojis(word: &str) -> Vec<String> {
	let mut used = HashSet::new();
	let mut out = Vec::new();
	for ch in word.chars() {
		for candidate in char_emoji_candidates(ch) {
			if used.insert(candidate) {
				out.push(candidate.to_owned());
				break;
			}
		}
	}
	out
}

pub fn is_arabic_char(ch: char) -> bool {
	matches!(
		ch,
		'\u{0600}'..='\u{06FF}'
			| '\u{0750}'..='\u{077F}'
			| '\u{08A0}'..='\u{08FF}'
			| '\u{FB50}'..='\u{FDFF}'
			| '\u{FE70}'..='\u{FEFF}'
	)
}

pub fn is_arabic_message_text(text: &str) -> bool {
	text.chars().any(is_arabic_char)
}

/// Smoked Liquid Glass panel styling shared by the corner dock and Word React popover.
fn glass_frame() -> egui::Frame {
	egui::Frame::new()
		.fill(egui::Color32::from_rgba_unmultiplied(16, 18, 26, 232))
		.stroke(egui::Stroke::new(
			1.0,
			egui::Color32::from_rgba_unmultiplied(255, 255, 255, 36),
		))
		.corner_radius(16.0)
		.inner_margin(egui::Margin::same(14))
		.shadow(egui::Shadow {
			offset: [0, 8],
			blur: 24,
			spread: 0,
			color: egui::Color32::from_rgba_unmultiplied(0, 0, 0, 140),
		})
}

fn glass_toggle(ui: &mut egui::Ui, label: &str, value: &mut bool) -> bool {
	let mut changed = false;
	ui.horizontal(|ui| {
		ui.label(
			egui::RichText::new(label)
				.size(12.5)
				.color(egui::Color32::from_rgb(220, 224, 234)),
		);
		ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
			let (rect, resp) =
				ui.allocate_exact_size(egui::vec2(32.0, 18.0), egui::Sense::click());
			let bg = if *value {
				egui::Color32::from_rgb(88, 101, 242)
			} else {
				egui::Color32::from_rgba_unmultiplied(255, 255, 255, 28)
			};
			ui.painter().rect_filled(rect, 9.0, bg);
			let knob_x = if *value {
				rect.right() - 9.0
			} else {
				rect.left() + 9.0
			};
			ui.painter().circle_filled(
				egui::pos2(knob_x, rect.center().y),
				6.5,
				egui::Color32::WHITE,
			);
			if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
				*value = !*value;
				changed = true;
			}
		});
	});
	changed
}

/// Inline Liquid Glass popover opened when clicking `A+` on a message's hover toolbar.
pub fn word_react_popover_ui(ctx: &egui::Context, hacker: &mut HackerState) {
	let Some(mut pop) = hacker.word_react_popover.take() else {
		return;
	};
	let screen = ctx.content_rect();
	let pos = egui::pos2(
		(pop.anchor.x - 120.0).clamp(screen.left() + 12.0, screen.right() - 260.0),
		(pop.anchor.y - 96.0).clamp(screen.top() + 12.0, screen.bottom() - 120.0),
	);
	let mut submit = false;
	let mut close = false;
	let area = egui::Area::new(egui::Id::unique("hacker_word_react_popover"))
		.order(egui::Order::Foreground)
		.fixed_pos(pos)
		.show(ctx, |ui| {
			glass_frame().show(ui, |ui| {
				ui.set_width(236.0);
				ui.horizontal(|ui| {
					ui.label(
						egui::RichText::new("Word React")
							.strong()
							.size(13.0)
							.color(egui::Color32::WHITE),
					);
					ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
						if ui.small_button("×").clicked() {
							close = true;
						}
					});
				});
				ui.add_space(6.0);
				let edit = ui.add(
					egui::TextEdit::singleline(&mut pop.input)
						.hint_text("Type word (e.g. DONE, A7A)")
						.desired_width(f32::INFINITY),
				);
				if pop.just_opened {
					edit.request_focus();
					pop.just_opened = false;
				}
				if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
					submit = true;
				}
				if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
					close = true;
				}
				ui.add_space(6.0);
				let preview = word_to_reaction_emojis(&pop.input);
				ui.horizontal(|ui| {
					let preview_text = if preview.is_empty() {
						"…".to_owned()
					} else {
						preview.join(" ")
					};
					ui.label(
						egui::RichText::new(preview_text)
							.size(13.0)
							.color(egui::Color32::from_rgb(160, 195, 255)),
					);
					ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
						if ui
							.add_enabled(
								!preview.is_empty(),
								egui::Button::new(
									egui::RichText::new("React").color(egui::Color32::WHITE),
								)
								.fill(egui::Color32::from_rgb(88, 101, 242)),
							)
							.clicked()
						{
							submit = true;
						}
					});
				});
			});
		});

	let outside_click = ctx.input(|i| i.pointer.primary_clicked())
		&& ctx
			.pointer_interact_pos()
			.is_some_and(|p| !area.response.rect.contains(p));

	if submit {
		let trimmed = pop.input.trim().to_owned();
		if !trimmed.is_empty() {
			hacker.config.react_word = trimmed.clone();
			hacker.save_config();
			hacker.enqueue_word_react(pop.message_id, &trimmed);
		}
		return;
	}
	if close || outside_click {
		return;
	}
	hacker.word_react_popover = Some(pop);
}

/// Hover-only Liquid Glass corner dock in the bottom-right corner.
/// Returns `(forward_clicked, zoom_delta)` so the caller can open the Forward dialog or adjust zoom.
pub fn hacker_dock_ui(
	ctx: &egui::Context,
	state: &State,
	hacker: &mut HackerState,
	zoom_percent: &mut u16,
) -> (bool, bool) {
	let mut forward_requested = false;
	let mut zoom_changed = false;
	let screen = ctx.content_rect();
	let selected_count = hacker.picked_msgs.len();
	let pointer = ctx.pointer_hover_pos();

	if !hacker.dock_open {
		let size = if selected_count > 0 {
			egui::vec2(52.0, 24.0)
		} else {
			egui::vec2(14.0, 14.0)
		};
		let dot_pos = egui::pos2(screen.right() - size.x - 14.0, screen.bottom() - size.y - 14.0);
		let resp = egui::Area::new(egui::Id::unique("hacker_dock_dot"))
			.order(egui::Order::Foreground)
			.fixed_pos(dot_pos)
			.show(ctx, |ui| {
				let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
				let hovered = r.hovered();
				let fill = if hovered {
					egui::Color32::from_rgba_unmultiplied(88, 101, 242, 210)
				} else {
					egui::Color32::from_rgba_unmultiplied(24, 28, 40, 175)
				};
				ui.painter().rect_filled(rect, size.y * 0.5, fill);
				ui.painter().rect_stroke(
					rect,
					size.y * 0.5,
					egui::Stroke::new(
						1.0,
						egui::Color32::from_rgba_unmultiplied(150, 175, 255, 110),
					),
					egui::StrokeKind::Inside,
				);
				if selected_count > 0 {
					ui.painter().text(
						rect.center(),
						egui::Align2::CENTER_CENTER,
						format!("✓ {selected_count}"),
						egui::FontId::proportional(11.0),
						egui::Color32::WHITE,
					);
				} else {
					ui.painter().circle_filled(
						rect.center(),
						3.0,
						egui::Color32::from_rgb(114, 137, 218),
					);
				}
				r
			});
		if resp.inner.hovered() || resp.inner.clicked() {
			hacker.dock_open = true;
		}
		return (false, false);
	}

	let panel_width = 248.0;
	let panel_pos = egui::pos2(
		(screen.right() - panel_width - 14.0).max(screen.left() + 8.0),
		(screen.bottom() - 340.0).max(screen.top() + 8.0),
	);
	let area = egui::Area::new(egui::Id::unique("hacker_dock_panel"))
		.order(egui::Order::Foreground)
		.fixed_pos(panel_pos)
		.show(ctx, |ui| {
			glass_frame().show(ui, |ui| {
				ui.set_width(panel_width - 28.0);
				ui.horizontal(|ui| {
					let (dot_rect, _) =
						ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
					ui.painter().circle_filled(
						dot_rect.center(),
						4.0,
						egui::Color32::from_rgb(100, 170, 255),
					);
					ui.label(
						egui::RichText::new("Exporter")
							.strong()
							.size(13.0)
							.color(egui::Color32::WHITE),
					);
					ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
						if selected_count > 0 && ui.small_button("Clear").clicked() {
							hacker.picked_msgs.clear();
							hacker.last_picked_msg = None;
						}
						let badge = if selected_count > 0 {
							format!("{selected_count} picked")
						} else {
							"All visible".to_owned()
						};
						ui.label(
							egui::RichText::new(badge)
								.size(11.0)
								.color(egui::Color32::from_rgb(165, 175, 195)),
						);
					});
				});

				ui.add_space(8.0);
				let fwd_label = if selected_count > 0 {
					format!("Forward Selected ({selected_count})")
				} else {
					"Forward Selected".to_owned()
				};
				if ui
					.add_enabled(
						selected_count > 0,
						egui::Button::new(
							egui::RichText::new(fwd_label).color(egui::Color32::WHITE),
						)
						.min_size(egui::vec2(ui.available_width(), 28.0))
						.fill(egui::Color32::from_rgba_unmultiplied(255, 255, 255, 20)),
					)
					.clicked()
				{
					forward_requested = true;
				}

				ui.add_space(4.0);
				if ui
					.add(
						egui::Button::new(
							egui::RichText::new("Copy TOON (LLM)")
								.strong()
								.color(egui::Color32::WHITE),
						)
						.min_size(egui::vec2(ui.available_width(), 30.0))
						.fill(egui::Color32::from_rgb(76, 94, 190)),
					)
					.clicked()
				{
					copy_messages_to_clipboard(ctx, state, hacker, ExportFormat::Toon);
				}

				ui.add_space(4.0);
				ui.columns(2, |cols| {
					if cols[0]
						.add(
							egui::Button::new("{} JSON")
								.min_size(egui::vec2(cols[0].available_width(), 26.0))
								.fill(egui::Color32::from_rgba_unmultiplied(255, 255, 255, 18)),
						)
						.clicked()
					{
						copy_messages_to_clipboard(ctx, state, hacker, ExportFormat::Json);
					}
					if cols[1]
						.add(
							egui::Button::new("MD")
								.min_size(egui::vec2(cols[1].available_width(), 26.0))
								.fill(egui::Color32::from_rgba_unmultiplied(255, 255, 255, 18)),
						)
						.clicked()
					{
						copy_messages_to_clipboard(ctx, state, hacker, ExportFormat::Markdown);
					}
				});

				ui.add_space(8.0);
				ui.separator();
				ui.add_space(4.0);
				ui.horizontal(|ui| {
					ui.label(
						egui::RichText::new("Word React")
							.size(12.0)
							.color(egui::Color32::from_rgb(200, 205, 220)),
					);
					ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
						let preview = word_to_reaction_emojis(&hacker.config.react_word).join(" ");
						ui.label(
							egui::RichText::new(preview)
								.size(11.5)
								.color(egui::Color32::from_rgb(140, 185, 255)),
						);
					});
				});
				if ui
					.add(
						egui::TextEdit::singleline(&mut hacker.config.react_word)
							.desired_width(f32::INFINITY),
					)
					.changed()
				{
					hacker.save_config();
				}

				ui.add_space(8.0);
				let mut changed = false;
				changed |= glass_toggle(ui, "Hide muted", &mut hacker.config.hide_muted);
				ui.add_space(3.0);
				changed |=
					glass_toggle(ui, "Hide members & activity", &mut hacker.config.hide_members);
				ui.add_space(3.0);
				changed |= glass_toggle(ui, "Arabic RTL", &mut hacker.config.rtl_arabic);
				ui.add_space(3.0);
				changed |= glass_toggle(
					ui,
					"Save deleted & edited",
					&mut hacker.config.save_deleted_edited,
				);
				if changed {
					hacker.save_config();
				}

				ui.add_space(6.0);
				ui.horizontal(|ui| {
					ui.label(
						egui::RichText::new("Zoom")
							.size(12.0)
							.color(egui::Color32::from_rgb(200, 205, 220)),
					);
					ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
						if ui.small_button("+").clicked() && *zoom_percent < 150 {
							*zoom_percent = (*zoom_percent + 5).min(150);
							zoom_changed = true;
						}
						ui.label(
							egui::RichText::new(format!("{zoom_percent}%"))
								.size(12.0)
								.color(egui::Color32::WHITE),
						);
						if ui.small_button("−").clicked() && *zoom_percent > 50 {
							*zoom_percent = zoom_percent.saturating_sub(5).max(50);
							zoom_changed = true;
						}
					});
				});

				if let Some(toast) = hacker.active_toast() {
					ui.add_space(4.0);
					ui.label(
						egui::RichText::new(toast)
							.size(11.0)
							.color(egui::Color32::from_rgb(130, 220, 175)),
					);
				} else {
					ui.add_space(2.0);
					ui.label(
						egui::RichText::new("Hover left of msg to select · Shift+Click range")
							.size(10.0)
							.color(egui::Color32::from_rgb(130, 138, 155)),
					);
				}
			});
		});

	let hovered_panel = pointer.is_some_and(|p| area.response.rect.expand(18.0).contains(p));
	if !hovered_panel && !ctx.memory(|m| m.focused().is_some()) {
		hacker.dock_open = false;
	}
	(forward_requested, zoom_changed)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn toon_serialization_escapes_and_formats_tabular_rows() {
		let msgs = vec![ExportMessage {
			id: "123".to_owned(),
			author: "Adham".to_owned(),
			time: "2026-12-08T09:11:57.902Z".to_owned(),
			link: "https://discord.com/channels/@me/1/123".to_owned(),
			reply_to: None,
			reactions: vec!["👍:2".to_owned()],
			attachments: Vec::new(),
			content: "hello, world\nnext".to_owned(),
		}];
		let toon = serialize_toon(&msgs);
		assert!(toon.starts_with("[1]{id,author,time,link,reply_to,reactions,attachments,content}:"));
		assert!(toon.contains("\"hello, world\\nnext\""));
		assert!(toon.contains(",null,👍:2,null,"));
	}

	#[test]
	fn word_react_uses_blue_indicators_and_repeat_fallbacks() {
		assert_eq!(word_to_reaction_emojis("A7A"), vec!["🇦", "7️⃣", "🅰️"]);
		assert_eq!(word_to_reaction_emojis("BOOK"), vec!["🇧", "🇴", "🅾️", "🇰"]);
		assert_eq!(word_to_reaction_emojis("١٢"), vec!["1️⃣", "2️⃣"]);
	}

	#[test]
	fn arabic_detection_handles_mixed_text() {
		assert!(is_arabic_message_text("hello مرحبا"));
		assert!(!is_arabic_message_text("hello world 123"));
	}
}
