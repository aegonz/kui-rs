//! The window's text view (macOS): a KUI-owned view over winit's view that
//! routes keys through AppKit's text system while the focus takes text.
//!
//! winit 0.30's own text client is stubs, and turning its IME on would
//! make it report keys twice once KUI read the text system's output, so
//! KUI keeps winit's IME off and puts its own view on top (F-213 §1).
//!
//! **The view.** [`TextView`] is a subview of winit's view, of its size and
//! resizing with it. It draws nothing (`wantsUpdateLayer` with an empty
//! `updateLayer`), and the window's Metal layer composites over its layer
//! by `zPosition`, wherever AppKit puts that layer among the sublayers of
//! winit's view's layer ([`TextView::layers_in_order`] checks). It answers
//! as winit's view does: it accepts first responder and the first mouse,
//! is flipped, wants Ctrl-Tab's key-down (`_wantsKeyDownForEvent:`) and
//! has no touch bar. It is not an accessibility element: hit tests and the
//! focused element are winit's view's.
//!
//! **Pointer events** hit this view, which covers winit's, so it forwards
//! each one to winit's view: the button downs, ups and drags, moves (AppKit
//! sends them to the first responder), the wheel, magnify, smart magnify,
//! rotate and pressure. Entered, exited and the cursor rect go to winit's
//! view directly, as the owner of its tracking area and cursor rect.
//! While text is marked, a mouse down goes to the input context first,
//! after the latest snapshot (the focus may have left the text): a press
//! it takes (a click on a clause) is consumed with its drags and its
//! release. The view keeps the primary mouse-down of the press held now
//! (one retain a press), dropped at its release, a loss of key or the
//! shut: a drag on the window's title-bar area hands it to AppKit, which
//! moves the window from where the press began
//! ([`TextView::take_kept_down`], `crate::window::title_bar`).
//!
//! **First responder.** The view takes it at install, and is made the
//! window's initial first responder in place of winit's view, so a click
//! never moves it. winit still gives it to its own view (after every
//! style-mask change, a full-screen exit by the green button among them),
//! and a style-mask change can leave it with the window. The view takes it
//! back on the next main-loop turn in the default run-loop mode (so after a
//! live resize or a full-screen animation ends), never inside the change,
//! whenever it finds winit's view or the window holding it:
//! - after its own `resignFirstResponder`, which AppKit sends whenever
//!   `makeFirstResponder:` moves first responder off it, to winit's view,
//!   to another view, or to nil (the window);
//! - after it moves to a window (`viewDidMoveToWindow`), which a frame
//!   view rebuild that re-parents the content view causes;
//! - when the window becomes key ([`TextView::focus_changed`]).
//!
//! That covers what key-value observing the window's `firstResponder`
//! would. The one change only that observer would see is first responder
//! moving to winit's view from a third responder that took it from this
//! view first; no KUI window has a third responder, and the next key
//! focus takes it back.
//!
//! **A key-down.**
//! 1. The view takes the UI thread's latest snapshot first
//!    ([`TextView::sync`], one atomic load when none is new), so it routes
//!    by the latest [`ImeMode`], which rides in the snapshot.
//! 2. With the mode `Disabled` (no text focus), the key goes to winit's
//!    `keyDown:` whole, with its text: the path a key takes without the view.
//! 3. Otherwise the view hands it to the input context (`handleEvent:`),
//!    which calls back `insertText:`, `setMarkedText:`, `unmarkText` or
//!    `doCommandBySelector:`. The text callbacks go down the window's
//!    channel at once as [`TextInputEvent`]s. `doCommandBySelector:` only
//!    records the selector, and its command if it maps one
//!    ([`selector_command`]); it never sends the action itself, so
//!    `insertTab:` or `cancelOperation:` cannot reach winit's view and
//!    report the key twice.
//! 4. Then ([`KeyRun::route`]): a key that raised a selector goes to winit's
//!    `keyDown:` with a [`KeyNote`]: the translator drops its text and gives
//!    it the mapped commands. A key the context did not take and that raised
//!    nothing goes whole. Any other key stops here: the text system used it
//!    (typed text, a composition, a candidate window's arrows, a
//!    press-and-hold repeat).
//!
//! **Key-ups and repeats.** A press belongs to the side that took its first
//! key-down ([`KeySet`]). A press the text system used is stopped: its
//! key-up is dropped, and so are its repeats once the mode is `Disabled`.
//! A press winit reported keeps its key-up, even when a repeat of it goes
//! to the text system after the mode turned `Text`. A later forwarded press
//! of a stopped key is winit's again. The window resigning key clears the
//! stopped keys, so a key held across it keeps its release.
//! `flagsChanged:` always goes to winit.
//!
//! **Cmd-period** (`cancelOperation:`, which AppKit sends to the first
//! responder) is routed after the latest snapshot. It cancels a
//! composition: the view discards the marked text, sends an empty
//! composition (discarding calls nothing back), and drops the key's
//! key-up. With no composition it goes to winit, which reports the key,
//! unless it is a repeat of a press the composition took. It goes with a
//! cancel note ([`KeyNote::cancel`]), so the translator reports it as
//! Escape: AppKit, not the key's character, decides what the cancel is. Sent with no
//! key-down current (by a menu item or an accessibility action), it does
//! nothing: winit's own handler reads a key code.
//!
//! **Key text winit can read** (F-769). winit makes a key's text and
//! logical key from the event's two strings (`characters`, and
//! `charactersIgnoringModifiers`) through objc2 0.5's unchecked conversion,
//! which slices a string's NULL `UTF8String` when it has no UTF-8 form (a
//! lone UTF-16 surrogate, which a keyboard layout or a posted event can
//! carry): an abort in a dev build, undefined behaviour in a release one
//! (`crate::ns_string`). So a key-down, key-up or Cmd-period the view
//! forwards whose strings have no UTF-8 form goes to winit as a copy with
//! them read lossy, each lone surrogate as U+FFFD (`readable_key`); a
//! Cmd-period's goes as a key-down, since winit's `cancelOperation:` reads
//! the current event, which the view cannot replace. A key AppKit sends
//! winit's view itself, while that view holds first responder until the
//! view takes it back, is still read unchecked.
//!
//! **The menu bar** (the rules are [`crate::window::menu_actions`]'s).
//! AppKit sends the actions of the Edit menu's items (`undo:`, `redo:`,
//! `cut:`, `copy:`, `paste:`, `selectAll:`), of the app's own items
//! (`kuiCommand:`, which names the item by its tag) and of the window's
//! Minimize, Close and full screen to the first responder, this view.
//! - **An Edit action or an app's item** takes the latest snapshot, then
//!   sends its command down the window's channel ([`TextHost::command`]),
//!   stamped with the key's OS time when a chord raised it (the key-down
//!   the view offered, kept as it offered it, else the one AppKit is
//!   dispatching). Cut, Paste and
//!   Select All commit a composition first, as Cmd-period cancels one: the
//!   input context's marked text is discarded (which calls nothing back),
//!   then an unmark that continues the composition is sent, stamped with
//!   the same key's time, so the field keeps the text as typed and the
//!   next key starts a new composition. Not
//!   while the input context has an event, which the view never calls
//!   into: the UI thread then ends the composition as the command reaches
//!   the field. Undo, Redo, Copy and an app's item leave a composition
//!   alone. An app's item sends one command per press: a held chord's
//!   repeats send nothing, so a held shortcut never repeats an app's action
//!   (the Edit and window items repeat, as AppKit's do). The window's
//!   actions go on to the window when it can do them. What cannot be done
//!   (Cut and Copy in a password field, a window that cannot do what its
//!   item asks) beeps, once for a held chord, and a shut view does
//!   nothing.
//! - **Validation** (`validateMenuItem:`) reads the mode and the field's
//!   selection the view already holds and takes no snapshot, so it never
//!   switches the input context from inside a menu's tracking. Cut and Copy
//!   follow the selection in a field and are greyed in a password field;
//!   an app's item whose chord a text field types (Command with Delete or
//!   an arrow) is greyed while a field has the focus; an app's item the
//!   window disabled is greyed, and a checkable one shows the window's
//!   check mark, both read from the window's menu words
//!   ([`TextHost::commands`]); the window's items take the window's own
//!   answer.
//! - **Chords.** A key-down with Command reaches this view's
//!   `performKeyEquivalent:` before the menu (AppKit offers it to the key
//!   window's views first), and in a key window the view takes the latest
//!   snapshot, as `keyDown:` does, then offers it to the main menu itself,
//!   once (no offer inside an offer), keeping the key-down for the action
//!   the menu runs. It searches the menu only for a chord some item of the
//!   live menu holds, the items AppKit and the user add included
//!   ([`crate::app::menu_chords`], F-564), and not for one held only by an
//!   app's item it would validate off; a chord passed by goes on as one
//!   the menu declined. On fixed keys (Cmd-Left, Cmd-Delete) the view
//!   marks that key-down, and the main menu skips its own search of it;
//!   any other passed chord AppKit's own search after the view still
//!   sees. The view drops the mark as its `keyDown:` is entered, or its
//!   `performKeyEquivalent:` for another key-down, and before its own
//!   search of the menu, which is never skipped. While it offers, the
//!   items whose actions check again as they run answer yes: Cut and
//!   Copy in a field (the selection the view holds lags the UI thread's),
//!   a password field's (whose action beeps) and the window's. A chord the
//!   menu took is stopped: its key-up is dropped, as a stopped press's is,
//!   and so are its repeats, by a second set apart from the stopped keys
//!   (whose repeats a typed key keeps for the text system); a fresh press
//!   of the key, or the window resigning key, ends it. Every press the
//!   menu took, repeats included, also goes down the window's channel
//!   (`InputEvent::MenuTook`), stamped with the key's time, whatever its
//!   item did: one that refused, a window's action, an app item's repeat
//!   and AppKit's own items send no command. A greyed item takes
//!   no typed chord, so that chord goes on to `keyDown:` as a key: in a key
//!   window that is an app's item the window disabled (while the view
//!   offers too), an app's item whose chord a field types, while a field
//!   has the focus, and any item of a shut view. An app's item the window
//!   disabled after the menu validated it (a menu left open across the
//!   change) sends nothing when clicked. The view finds and fires the
//!   chord's item itself, with no search of the menu and no title
//!   highlight, and falls back to the menu's search when it finds none or
//!   declines it ([`crate::app::menu_fire::ROUTE`], F-563's route,
//!   `send`); a dev build's switch picks another arm. The menu's own
//!   search fires the first chord a new bar or an activation offers (the
//!   prime, which fills the lazy Services and Window menus before the
//!   walk) and every chord while a menu fills itself.
//!
//! **The mode** is the latest snapshot's ([`kui_types::ImeSnapshot::mode`]),
//! applied as the view takes it ([`TextView::sync`]), so it changes only
//! where a snapshot is taken: never inside a text callback, nor while the
//! input context has an event (a run-loop turn the input method's round
//! trip runs takes nothing), nor inside the view's own calls to the input
//! context as it takes one (a run-loop turn there takes nothing either;
//! the outer take takes what came meanwhile). It is applied before any
//! other call the take makes, so AppKit's queries meanwhile answer by it.
//! The view routes by the owner it answers for. A view shut before its
//! window closes ([`TextView::shut`]) is `Disabled` from then on, applied
//! at once, or as the input context hands back the event it has, or as the
//! take in progress ends. The change is written once over the view's calls
//! (the private `ModeView`), so the tests run it in its shipped order with
//! a fake view whose AppKit calls run a turn.
//!
//! **The input context** is the view's one `NSTextInputContext`, answered
//! from `inputContext` only while the mode is not `Disabled`, so the
//! Character Viewer and dictation do not target a chart or a button. The
//! view activates it when the mode turns on in a key window whose first
//! responder it is (read after the change's other calls, as secure input's
//! hold is: a run-loop turn in them may move the key window), and when the
//! mode goes `Disabled`, or from `Text` to `Password` or back, it discards
//! any marked text and deactivates it (then activates it again for the
//! other kind of text, so the input source follows the new limits). A
//! field that keeps the focus across that change (a password shown as
//! text) is told its composition ended, by an empty one, as Cmd-period
//! does.
//!
//! **Passwords.** While the mode is `Password` the view holds macOS's
//! secure event input whenever its window is key ([`SecureInput`]: taken
//! when the field gets the focus or the window becomes key, given back when
//! it loses either, at close, and when the view goes), limits the input
//! context to the Roman input sources (`allowedInputSourceLocales`, as
//! AppKit's secure field does), names its content a password
//! (`NSTextContent`), and answers no substring. The UI thread hides the
//! field's text before it publishes it (`kui_types::ImeSnapshotLocal::hide`).
//!
//! **The client properties** of macOS 14 place the system's own accessories
//! (the input source's indicator, dictation's glyph) at KUI's caret: the
//! union of the visible selection and the field's visible part, in screen
//! coordinates, and the accessory's placement, at the edge of the visible
//! part on the caret's side when the caret is scrolled out of view.
//!
//! **Answers** come from the UI thread's snapshot of the focused field with
//! the inputs this view sent since applied ([`crate::app::ime_overlay`]):
//! the selected and marked ranges, a substring of the 64 units around the
//! selection (none outside them), made straight from its UTF-16 units and
//! carrying the field's font (whose attributes the view keeps per size),
//! the first rect of a range (the caret's while inputs are in flight), and
//! the character under a point. With no field answered yet, the marked
//! range is the marked text as AppKit set it, and the rest is empty. The
//! view takes a newer snapshot ([`TextView::sync`]) at each main-loop turn,
//! when the UI thread wakes it ([`TextView::ime_wake`]), before a key-down,
//! a mouse down it offers the input context, and Cmd-period, and after the
//! input context hands back an event, never inside a text callback or while
//! the input context has an event: a snapshot whose barrier ended the
//! view's composition discards the marked text, any newer one invalidates
//! the characters' rects, and one whose mode differs applies it. The same
//! wake makes the window's owed host calls, the cursor's and the
//! background's ([`TextHost::make_calls`]): the UI thread reaches the main
//! thread through it, with no allocation, for the snapshot and the calls.
//!
//! **Stamps.** A text input raised inside the view's own `keyDown:` gets
//! the key's OS time; one raised outside (the Character Viewer,
//! dictation, Cmd-period) its receipt ([`TextHost::send`]); a menu chord's
//! commit and command, the time of the key-down the view holds.
//!
//! **Costs**, on the main thread, none on the frame path:
//! - per pointer event: the forward, one message send, and a weak load of
//!   winit's view;
//! - per key with no text focus: one atomic load (the snapshot), the mode
//!   check and the forward;
//! - per key with text focus: one `handleEvent:` (a round trip to the input
//!   method's process with an input method on), and per text callback one
//!   channel send; a forwarded key adds one note;
//! - per key-down, in `performKeyEquivalent:`: the mark's thread-local
//!   take and pointer compare, a type and a flag test, and with Command
//!   held the window's key test, the snapshot check (one
//!   atomic load when nothing is new; `keyDown:` then finds nothing new),
//!   the live menu's chord table ([`crate::app::menu_chords`]: about 1 us
//!   headless, no allocation), and a search of the menu only for a chord
//!   its items could take, its time logged at debug level (a chord the
//!   view passes by on a letter, digit or symbol, or one the menu
//!   declines, AppKit searches again after the view, and pays that
//!   search's cost; one passed by on fixed keys is marked, one retain, and
//!   AppKit's main menu skips it; with debug events on, the chord's whole
//!   dispatch, to its `keyDown:`, is logged there); when the
//!   menu takes it, one clock read and one channel send (the press it
//!   took); a new main menu is walked after its first search, and again
//!   after the app becomes active (about 90 us headless);
//! - per key-down in `keyDown:`: the mark's thread-local take and one
//!   `Cell` take (the declined chord's stamp, `None` with debug events
//!   off);
//! - per key forwarded to winit (a key-down, a key-up, Cmd-period's
//!   key-down): its two strings and their UTF-8 lengths, four message
//!   sends and no allocation (about 60 ns in a release build); a copy
//!   only for a key whose strings have no UTF-8 form (about 250 ns);
//! - per menu action: the snapshot check, one clock read and one channel
//!   send, and no read of the current event inside an offer (the offered
//!   key-down is kept), one outside it; a refusal asks for the alert
//!   sound in the key's dispatch, which only hands its play to the
//!   alert's thread (`app::alert`, timed at debug level); an app's
//!   item's action reads its enabled bit (relaxed loads); per validation
//!   the mode and the prediction's selection and, for an app's item, its
//!   bits in the window's menu words (one relaxed load of each word it
//!   needs; a checkable item's state is set); no allocation.
//!
//! **Invariant.** The view holds no borrow across a call that can call back
//! into it or into winit: its state is in `Cell`s, the overlay, the key
//! notes and the host's clock are borrowed only inside their own calls
//! (the clock's stamp reads the current event, which cannot call back),
//! and a forward can re-enter the host's handler.

use std::cell::{Cell, OnceCell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use objc2_06::rc::{Retained, Weak};
use objc2_06::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2_06::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class,
    msg_send, sel,
};
use objc2_app_kit_03::{
    NSApplication, NSAutoresizingMaskOptions, NSControlStateValueOff, NSControlStateValueOn,
    NSEvent, NSEventModifierFlags, NSEventType, NSFont, NSFontAttributeName, NSMenu, NSMenuItem,
    NSMenuItemValidation, NSResponder, NSTextContent, NSTextContentType, NSTextContentTypePassword,
    NSTextCursorAccessoryPlacement, NSTextInputClient, NSTextInputContext, NSView, NSWindow,
};
use objc2_foundation_03::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSDictionary, NSNotFound, NSPoint,
    NSProcessInfo, NSRange, NSRect, NSSize, NSString, NSUInteger,
};

use kui_types::{
    Command, CommandId, EditDirection, EditUnit, ImeMode, ImeSnapshot, PASTE_CEILING, Point, Rect,
    TextCommand, TextEntry, Utf16Range,
};

use crate::app::ime_overlay::{Accessory, ImeOverlay};
use crate::app::ime_slot::{ImeSlot, ImeWake};
use crate::app::menu::{CommandWords, ItemTag};
use crate::app::menu_chords::{self, Chord, Gate, Gated, Pass};
use crate::app::menu_fire::{self, Fire};
use crate::app::menu_titles::{self, MenuTitles};
use crate::input::{
    ImeReplace, KeyNote, KeyNotes, KeyText, KeyTime, Modifiers, TextFrom, TextInputEvent,
};
use crate::ns_string::{has_no_utf8, lossy_copy, lossy_of, of_units, utf8_of};
use crate::window::main_wake::MainWakeSource;
use crate::window::menu_actions::{self, Act, ActState, ItemState, MenuAction, OfferState};
use crate::window::secure_input::SecureInput;

/// The substring's attributes: the field's font.
type Attributes = NSDictionary<NSAttributedStringKey, AnyObject>;

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    /// AppKit's locale identifier for every Roman input source
    /// (`NSTextView.h`), declared here to keep the bindings' `NSTextView`
    /// feature, and its dependencies, out of the build.
    static NSAllRomanInputSourcesLocaleIdentifier: &'static NSString;
}

/// An installed text view, held by the app that owns its window.
pub type TextViewRef = Retained<TextView>;

/// What the text view needs from the app that owns its window. Main thread
/// only.
pub trait TextHost {
    /// Make the window's owed host calls (the cursor's, the background's
    /// and the pasteboard's), as the host does at each turn, and send on
    /// the events its outbox holds. Returns the number of the window's last
    /// clipboard write the host has taken
    /// (`crate::app::host_calls::HostCallCell::clipboard_taken`), read
    /// after the calls: the mark a Paste read next carries; the last number
    /// taken also when the window is gone.
    fn make_calls(&self) -> u32;
    /// Number `input` and send it down the window's channel: stamped with
    /// the key's OS time when it was raised inside the view's own
    /// `keyDown:` (`from.key`), else with its receipt. Returns its number.
    fn send(&self, input: TextInputEvent, from: TextFrom) -> TextEntry;
    /// Send `command`, which a menu item or its chord raised, down the
    /// window's channel, with `text`, a Paste's (empty for any other):
    /// stamped with `key`, the OS time of the key-down that raised it, else
    /// with its receipt (a menu click). It takes no number: the channel
    /// keeps it in order with the inputs around it.
    ///
    /// `seen`: a Paste's mark of order, the number [`Self::make_calls`]
    /// returned before the pasteboard was read (0 for any other command);
    /// the window pastes its own last write instead when the read came
    /// before it. `repeat`: a held chord's key repeat raised it (false for
    /// a click and for the press), so a refusal owes no beep.
    fn command(
        &self,
        command: Command,
        text: String,
        seen: u32,
        repeat: bool,
        key: Option<KeyTime>,
    );
    /// The text on the pasteboard, for a Paste, read here on the main
    /// thread (`crate::app::host_calls::read_clipboard`); `None` when it
    /// holds none or the app opened no pasteboard.
    fn read_clipboard(&self) -> Option<String>;
    /// Tell the window, down its channel, that the menu took the key press
    /// whose key-down came at `at`, its OS time, which stamps it
    /// ([`crate::input::InputEvent::MenuTook`]; told after the item ran, so
    /// an item that held the main thread past the clock's age bound gets
    /// its receipt instead): whatever its item did, also when it sent no
    /// command. It takes no number.
    fn menu_took(&self, at: KeyTime);
    /// The window's menu words, which the window publishes and the view
    /// reads as AppKit validates an app's item and as the item's action
    /// runs, so a click on a menu left open across a change obeys them
    /// (`crate::app::host_calls::HostCallCell::commands`).
    fn commands(&self) -> &CommandWords;
    /// The window's run-time menu titles, which the window publishes and
    /// the view reads as AppKit validates Undo, Redo and a retitled item:
    /// their enabled bits always, their titles only as the menu opens
    /// (`crate::app::host_calls::HostCallCell::titles`).
    fn titles(&self) -> &MenuTitles;
}

/// The editing command AppKit's action `selector` stands for.
///
/// The table holds the standard key-binding actions of `NSResponder.h`
/// that edit one line or paragraph. An action with no command here
/// (`insertNewline:`, `insertTab:`, `cancelOperation:`, `moveUp:`, `noop:`,
/// the page and scroll moves, the case changes, transposes and yanks, and
/// `deleteBackwardByDecomposingPreviousCharacter:`) gives none: its key
/// goes on with no text, and a widget reads the key itself.
///
/// A single-line field takes the document as its line, so Home and End
/// (`scrollToBeginningOfDocument:`, `scrollToEndOfDocument:`) move to its
/// ends, as `kui_core::input::text_command`'s table does.
pub fn selector_command(selector: &[u8]) -> Option<TextCommand> {
    use EditDirection::{Backward, Forward, Left, Right};
    use EditUnit::{Document, Grapheme, Line, Paragraph, Word};
    let moves = |dir, unit, extend| Some(TextCommand::Move { dir, unit, extend });
    let deletes = |dir, unit| Some(TextCommand::Delete { dir, unit });
    let (action, extend) = match selector.strip_suffix(b"AndModifySelection:") {
        Some(action) => (action, true),
        None => (selector.strip_suffix(b":")?, false),
    };
    match action {
        b"moveLeft" => moves(Left, Grapheme, extend),
        b"moveRight" => moves(Right, Grapheme, extend),
        b"moveBackward" => moves(Backward, Grapheme, extend),
        b"moveForward" => moves(Forward, Grapheme, extend),
        b"moveWordLeft" => moves(Left, Word, extend),
        b"moveWordRight" => moves(Right, Word, extend),
        b"moveWordBackward" => moves(Backward, Word, extend),
        b"moveWordForward" => moves(Forward, Word, extend),
        b"moveToLeftEndOfLine" => moves(Left, Line, extend),
        b"moveToRightEndOfLine" => moves(Right, Line, extend),
        b"moveToBeginningOfLine" => moves(Backward, Line, extend),
        b"moveToEndOfLine" => moves(Forward, Line, extend),
        b"moveToBeginningOfParagraph" => moves(Backward, Paragraph, extend),
        b"moveToEndOfParagraph" => moves(Forward, Paragraph, extend),
        b"moveParagraphBackward" if extend => moves(Backward, Paragraph, true),
        b"moveParagraphForward" if extend => moves(Forward, Paragraph, true),
        b"moveToBeginningOfDocument" => moves(Backward, Document, extend),
        b"moveToEndOfDocument" => moves(Forward, Document, extend),
        b"scrollToBeginningOfDocument" if !extend => moves(Backward, Document, false),
        b"scrollToEndOfDocument" if !extend => moves(Forward, Document, false),
        _ if extend => None,
        b"deleteBackward" => deletes(Backward, Grapheme),
        b"deleteForward" => deletes(Forward, Grapheme),
        b"deleteWordBackward" => deletes(Backward, Word),
        b"deleteWordForward" => deletes(Forward, Word),
        b"deleteToBeginningOfLine" => deletes(Backward, Line),
        b"deleteToEndOfLine" => deletes(Forward, Line),
        b"deleteToBeginningOfParagraph" => deletes(Backward, Paragraph),
        b"deleteToEndOfParagraph" => deletes(Forward, Paragraph),
        b"selectAll" => Some(TextCommand::SelectAll),
        _ => None,
    }
}

/// What the text system did with one key-down while the view handed it
/// over: the callbacks it made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyRun {
    /// A text callback ran: an insert, a composition, an unmark.
    texts: bool,
    /// A selector was recorded, mapped or not.
    selected: bool,
    /// The key's note: its mapped commands, in order.
    note: KeyNote,
    /// The modifiers held.
    modifiers: Modifiers,
}

/// Where a key-down goes after the text system had it ([`KeyRun::route`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// To winit with this note: no text, these commands.
    Noted(KeyNote),
    /// To winit whole, with its text.
    Whole,
    /// Nowhere: the text system used it.
    Stop,
}

impl KeyRun {
    /// The run for key `code`, with `modifiers` held, before any callback.
    pub const fn new(code: u16, modifiers: Modifiers) -> Self {
        Self {
            texts: false,
            selected: false,
            note: KeyNote::new(code as u32),
            modifiers,
        }
    }

    /// A text callback ran.
    pub const fn text(&mut self) {
        self.texts = true;
    }

    /// A selector was recorded, with the command it maps to; false when the
    /// note was full and the command was not kept.
    pub fn selector(&mut self, command: Option<TextCommand>) -> bool {
        self.selected = true;
        command.is_none_or(|command| self.note.push(command))
    }

    /// Where the key goes: on with its note when it raised a selector,
    /// whole when the context did not take it and nothing was called back,
    /// and nowhere otherwise.
    pub const fn route(self, taken: bool) -> Route {
        if self.selected {
            Route::Noted(self.note)
        } else if !taken && !self.texts {
            Route::Whole
        } else {
            Route::Stop
        }
    }
}

/// The keys whose presses the text system used, by virtual key code (the
/// 128 a Mac keyboard has; a code past them is never held): their key-ups
/// are dropped (module doc).
///
/// Two 64-bit words, not a `u128`: the view's ivars must stay 8-byte
/// aligned ([`TextViewIvars`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeySet([u64; 2]);

impl KeySet {
    /// `code`'s word and bit, when it is one of the 128.
    const fn bit(code: u16) -> Option<(usize, u64)> {
        if code < 128 {
            Some(((code / 64) as usize, 1 << (code % 64)))
        } else {
            None
        }
    }

    /// Whether `code` is held.
    pub const fn contains(&self, code: u16) -> bool {
        match Self::bit(code) {
            Some((word, bit)) => self.0[word] & bit != 0,
            None => false,
        }
    }

    /// The text system used a key-down of `code`: a first press becomes
    /// its own, and a repeat leaves the press with the side that took it.
    pub const fn used(&mut self, code: u16, repeat: bool) {
        if !repeat {
            self.insert(code);
        }
    }

    /// Whether a key-down of `code` the text system does not take is
    /// dropped: a repeat of a press the text system used.
    pub const fn drops(&self, code: u16, repeat: bool) -> bool {
        repeat && self.contains(code)
    }

    /// Add `code`.
    pub const fn insert(&mut self, code: u16) {
        if let Some((word, bit)) = Self::bit(code) {
            self.0[word] |= bit;
        }
    }

    /// Remove `code`; whether it was held.
    pub const fn remove(&mut self, code: u16) -> bool {
        let Some((word, bit)) = Self::bit(code) else {
            return false;
        };
        let held = self.0[word] & bit != 0;
        self.0[word] &= !bit;
        held
    }

    /// A key-down of `code` reached `keyDown:`, with `self` the keys whose
    /// press the menu took (the view's `menu_taken`): whether it is
    /// dropped, as a repeat of one of them. A fresh press of the key is no
    /// longer the menu's, whatever route it then takes.
    pub const fn menu_drops(&mut self, code: u16, repeat: bool) -> bool {
        if repeat {
            self.contains(code)
        } else {
            self.remove(code);
            false
        }
    }
}

/// The text view's state: `Cell`s only, so no borrow can be held across a
/// call into AppKit or winit (module doc). It must stay 8-byte aligned:
/// objc2 0.6 registers no ivars aligned past 8 and panics at the class's
/// first use, which is a window's install.
#[doc(hidden)]
pub struct TextViewIvars {
    /// winit's view, under this one.
    winit: Weak<NSView>,
    /// The one input context, made at install.
    context: OnceCell<Retained<NSTextInputContext>>,
    /// The app's side, set at install.
    host: OnceCell<Box<dyn TextHost>>,
    /// The translator's notes.
    notes: KeyNotes,
    /// What the UI thread last published for this view.
    slot: ImeSlot,
    /// The answers: that snapshot with the inputs in flight. Borrowed only
    /// inside its own calls.
    overlay: RefCell<ImeOverlay>,
    /// The UI thread's wake, set at install: it makes the window's owed
    /// host calls ([`TextHost::make_calls`]), then takes the slot's latest
    /// snapshot ([`TextView::sync`]).
    wake: OnceCell<MainWakeSource>,
    /// The mode the view routes by: the latest snapshot's, `Disabled` once
    /// shut.
    mode: Cell<ImeMode>,
    /// The window is closing ([`TextView::shut`]): the mode stays
    /// `Disabled`.
    shut: Cell<bool>,
    /// Secure event input, held while the mode is `Password` in a key
    /// window.
    secure: SecureInput,
    /// The last substring's attributes, by the bits of its font size.
    attributes: Cell<Option<(u32, Retained<Attributes>)>>,
    /// The marked text's length in UTF-16 units, as AppKit last set it; 0
    /// with none.
    marked: Cell<usize>,
    /// The key-down the text system has now, while it has it.
    run: Cell<Option<KeyRun>>,
    /// The keys whose key-ups are dropped.
    stopped: Cell<KeySet>,
    /// The keys whose press the menu took: their repeats are dropped
    /// ([`KeySet::menu_drops`]).
    menu_taken: Cell<KeySet>,
    /// A Paste was refused at the host's ceiling in the press held now
    /// ([`MenuView::ceiling_refused`]).
    ceiling_refused: Cell<bool>,
    /// The key-down the view is offering to the menu, while it offers one
    /// ([`MenuView::offer`]).
    offered: Cell<Option<KeyDown>>,
    /// The mouse buttons whose press the input context took, by number.
    taken: Cell<u32>,
    /// The primary mouse-down of the press held now, for a window drag
    /// ([`TextView::take_kept_down`]): kept as the press reaches winit's
    /// view, dropped at its release, at a loss of key and at the shut.
    kept: Cell<Option<Retained<NSEvent>>>,
    /// A take-back of first responder is scheduled.
    reclaiming: Cell<bool>,
    /// An accessibility query is being forwarded (guards re-entry).
    asking: Cell<bool>,
    /// The input context has an event ([`TextView::handle`]): a wake then
    /// waits for its return.
    handling: Cell<bool>,
    /// A snapshot is being taken ([`TextView::sync`]): a sync inside one of
    /// its AppKit calls leaves the slot to it.
    syncing: Cell<bool>,
    /// The menu search running now, with its stamps, while debug events
    /// are on ([`search_menu`]); `None` otherwise.
    search: Cell<Option<SearchProbe>>,
    /// The last Command key-down the view declined in
    /// `performKeyEquivalent:`, stamped while debug events are on, until
    /// it reaches `keyDown:` ([`TextView::reached`]); `None` otherwise.
    declined: Cell<Option<Declined>>,
}

const _: () = assert!(
    align_of::<TextViewIvars>() <= 8,
    "objc2 0.6 registers no ivars aligned past 8 bytes"
);

/// Forward `$event` to winit's view's `$sel`.
macro_rules! forward {
    ($view:expr, $sel:ident : $event:expr) => {
        if let Some(winit) = $view.ivars().winit.load() {
            // SAFETY: winit's view implements this responder method, which
            // takes one object and returns nothing.
            let () = unsafe { msg_send![&*winit, $sel: $event] };
        }
    };
}

/// Forward the key event `$event` to winit's view's `$sel` as winit can
/// read it, `$readable` ([`readable_key`]): itself, a copy, or, when no
/// copy could be made, not at all.
macro_rules! forward_key {
    ($view:expr, $sel:ident : $event:expr, $readable:expr) => {
        match $readable {
            Readable::Itself => forward!($view, $sel: $event),
            Readable::Copy(copy) => forward!($view, $sel: &*copy),
            Readable::Unreadable => {}
        }
    };
}

/// A key event as winit can read it ([`readable_key`]).
enum Readable {
    /// The event itself: both its strings have a UTF-8 form.
    Itself,
    /// A copy with its strings read lossy.
    Copy(Retained<NSEvent>),
    /// Its strings have no UTF-8 form and AppKit made no copy (not seen).
    Unreadable,
}

/// The key event `event` as winit can read it: itself when both its
/// strings (`characters`, `charactersIgnoringModifiers`) have a UTF-8 form
/// or are missing, else a copy whose strings are read lossy, each lone
/// surrogate as U+FFFD ([`lossy_copy`]). winit reads both through objc2
/// 0.5's unchecked conversion (module doc, F-769). An ordinary key costs
/// its two strings and their UTF-8 lengths.
fn readable_key(event: &NSEvent) -> Readable {
    let characters = event.characters();
    let plain = event.charactersIgnoringModifiers();
    let unreadable =
        |string: &Option<Retained<NSString>>| string.as_deref().is_some_and(has_no_utf8);
    if unreadable(&characters) || unreadable(&plain) {
        lossy_key(event, characters.as_deref(), plain.as_deref())
    } else {
        Readable::Itself
    }
}

/// A copy of the key event `event` with its strings `characters` and
/// `plain` read lossy (a missing one empty): the fields winit reads kept
/// (the type, place, modifier flags, time, window number, repeat and key
/// code), as winit's own copy for Option as Alt keeps them.
#[cold]
#[inline(never)]
fn lossy_key(event: &NSEvent, characters: Option<&NSString>, plain: Option<&NSString>) -> Readable {
    let lossy = |string: Option<&NSString>| string.map_or_else(NSString::new, lossy_copy);
    let (characters, plain) = (lossy(characters), lossy(plain));
    // SAFETY: NSEvent's class factory, with its signature: a key event's
    // type, a point, flags, a time, a window number, a nil context, two
    // strings, a `BOOL` and a key code in, an event out. `event` is a key
    // event, whose fields these getters read.
    let copy: Option<Retained<NSEvent>> = unsafe {
        msg_send![
            NSEvent::class(),
            keyEventWithType: event.r#type(),
            location: event.locationInWindow(),
            modifierFlags: event.modifierFlags(),
            timestamp: event.timestamp(),
            windowNumber: event.windowNumber(),
            context: std::ptr::null::<AnyObject>(),
            characters: &*characters,
            charactersIgnoringModifiers: &*plain,
            isARepeat: event.isARepeat(),
            keyCode: event.keyCode()
        ]
    };
    copy.map_or_else(
        || {
            tracing::warn!("a key event whose text has no UTF-8 form was not copied; dropped");
            Readable::Unreadable
        },
        Readable::Copy,
    )
}

/// A mouse down: offered to the input context first while text is marked.
macro_rules! mouse_down {
    ($view:expr, $sel:ident : $event:expr) => {
        if !$view.context_took($event) {
            forward!($view, $sel: $event);
        }
    };
}

/// A drag or a release: dropped when the context took its press.
macro_rules! mouse_after {
    ($view:expr, $sel:ident : $event:expr, $up:expr) => {
        if !$view.taken_press($event, $up) {
            forward!($view, $sel: $event);
        }
    };
}

define_class!(
    /// The window's text view (module doc).
    //
    // SAFETY:
    // - NSView has no subclassing requirement this breaks: the overrides
    //   call super where they keep its behaviour (`resignFirstResponder`,
    //   `viewDidMoveToWindow`) and answer the rest themselves.
    // - The NSTextInputClient methods have the protocol's signatures.
    #[unsafe(super(NSView, NSResponder, objc2_foundation_03::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "KuiTextView"]
    #[ivars = TextViewIvars]
    pub struct TextView;

    impl TextView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, event: Option<&NSEvent>) -> bool {
            self.ivars().winit.load().is_none_or(|winit| {
                // SAFETY: NSView's method, with its signature.
                unsafe { msg_send![&*winit, acceptsFirstMouse: event] }
            })
        }

        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {}

        #[unsafe(method(_wantsKeyDownForEvent:))]
        fn wants_key_down_for_event(&self, _event: &NSEvent) -> bool {
            true
        }

        #[unsafe(method_id(touchBar))]
        fn touch_bar(&self) -> Option<Retained<AnyObject>> {
            None
        }

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            false
        }

        #[unsafe(method_id(accessibilityHitTest:))]
        fn accessibility_hit_test(&self, point: NSPoint) -> Option<Retained<AnyObject>> {
            self.ask_winit(|winit| {
                // SAFETY: NSAccessibility's method, with its signature.
                unsafe { msg_send![winit, accessibilityHitTest: point] }
            })
        }

        #[unsafe(method_id(accessibilityFocusedUIElement))]
        fn accessibility_focused_ui_element(&self) -> Option<Retained<AnyObject>> {
            self.ask_winit(|winit| {
                // SAFETY: NSAccessibility's method, with its signature.
                unsafe { msg_send![winit, accessibilityFocusedUIElement] }
            })
        }

        #[unsafe(method_id(inputContext))]
        fn input_context(&self) -> Option<Retained<NSTextInputContext>> {
            self.text_context().cloned()
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            // SAFETY: NSResponder's method, with its signature.
            let resigned: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if resigned {
                self.reclaim_later();
            }
            resigned
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            // SAFETY: NSView's method, with its signature.
            let () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
            if self.window().is_some() {
                self.reclaim_later();
            }
        }

        #[unsafe(method(kuiTakeFirstResponder:))]
        fn take_first_responder(&self, _sender: Option<&AnyObject>) {
            self.ivars().reclaiming.set(false);
            if self.reclaim() {
                tracing::debug!("the text view takes first responder back");
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            // The main menu has had its turn: no mark outlives it.
            menu_chords::clear();
            self.reached(event);
            self.route_key_down(
                event.keyCode(),
                event.isARepeat(),
                || modifiers_of(event),
                |run| match self.text_context().cloned() {
                    Some(context) => self.handle(&context, event, Some(run)),
                    // Not reached: the route hands a key over only while
                    // the context answers.
                    None => (false, None),
                },
                |note| {
                    // A key that cannot go to winit leaves no note for
                    // the next one.
                    let readable = readable_key(event);
                    if let Some(note) = note
                        && !matches!(readable, Readable::Unreadable)
                    {
                        self.ivars().notes.push(note);
                    }
                    forward_key!(self, keyDown: event, readable);
                },
            );
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            let mut stopped = self.ivars().stopped.get();
            if stopped.remove(event.keyCode()) {
                self.ivars().stopped.set(stopped);
            } else {
                forward_key!(self, keyUp: event, readable_key(event));
            }
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            forward!(self, flagsChanged: event);
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, sender: Option<&AnyObject>) {
            self.sync();
            // A menu item, a button or an accessibility action can send it
            // too, with no key event current: only a key-down has a key
            // code, and winit's own `cancelOperation:` reads one.
            let mtm = MainThreadMarker::from(self);
            let key = objc2_app_kit_03::NSApplication::sharedApplication(mtm)
                .currentEvent()
                .filter(|event| event.r#type() == NSEventType::KeyDown);
            match self.text_context() {
                Some(context) if self.ivars().marked.get() > 0 => {
                    context.discardMarkedText();
                    self.ivars().marked.set(0);
                    self.send(
                        cancelled(),
                        TextFrom {
                            key: None,
                            at: None,
                            continues: true,
                        },
                    );
                    if let Some(key) = key {
                        self.stop(key.keyCode(), key.isARepeat());
                    }
                }
                _ => {
                    let Some(key) = key else {
                        return;
                    };
                    let mut stopped = self.ivars().stopped.get();
                    if !stopped.drops(key.keyCode(), key.isARepeat()) {
                        stopped.remove(key.keyCode());
                        self.ivars().stopped.set(stopped);
                        // winit's `cancelOperation:` reads the current
                        // event, which the view cannot replace: a key
                        // whose text winit cannot read goes to its
                        // `keyDown:` as a copy, which winit reports as the
                        // same key (its IME is off).
                        // The cancel note goes with a key winit reads; an
                        // unreadable one leaves none for the next key.
                        let readable = readable_key(&key);
                        if !matches!(readable, Readable::Unreadable) {
                            self.ivars().notes.push(KeyNote::cancel(u32::from(key.keyCode())));
                        }
                        match readable {
                            Readable::Itself => forward!(self, cancelOperation: sender),
                            Readable::Copy(copy) => forward!(self, keyDown: &*copy),
                            Readable::Unreadable => {}
                        }
                    }
                }
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            // A new press ends any kept one: one whose release never came
            // stays no longer, and a press the input method takes (during a
            // composition) is never a drag.
            drop(self.ivars().kept.take());
            if self.context_took(event) {
                return;
            }
            // Kept before winit hears it, so a drag the press starts finds
            // it: one retain a press.
            self.ivars().kept.set(Some(event.retain()));
            forward!(self, mouseDown: event);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            drop(self.ivars().kept.take());
            mouse_after!(self, mouseUp: event, true);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            mouse_after!(self, mouseDragged: event, false);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            mouse_down!(self, rightMouseDown: event);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            mouse_after!(self, rightMouseUp: event, true);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            mouse_after!(self, rightMouseDragged: event, false);
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            mouse_down!(self, otherMouseDown: event);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            mouse_after!(self, otherMouseUp: event, true);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            mouse_after!(self, otherMouseDragged: event, false);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            forward!(self, mouseMoved: event);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            forward!(self, scrollWheel: event);
        }

        #[unsafe(method(magnifyWithEvent:))]
        fn magnify_with_event(&self, event: &NSEvent) {
            forward!(self, magnifyWithEvent: event);
        }

        #[unsafe(method(smartMagnifyWithEvent:))]
        fn smart_magnify_with_event(&self, event: &NSEvent) {
            forward!(self, smartMagnifyWithEvent: event);
        }

        #[unsafe(method(rotateWithEvent:))]
        fn rotate_with_event(&self, event: &NSEvent) {
            forward!(self, rotateWithEvent: event);
        }

        #[unsafe(method(pressureChangeWithEvent:))]
        fn pressure_change_with_event(&self, event: &NSEvent) {
            forward!(self, pressureChangeWithEvent: event);
        }

        /// A key-down with Command in the key window: offered to the menu
        /// first, after the latest snapshot (module doc). Any other goes as
        /// NSView's does.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let taken = self.key_equivalent(event, || {
                self.window().is_some_and(|window| window.isKeyWindow())
            });
            // SAFETY: NSView's method, with its signature.
            taken || unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }

        #[unsafe(method(undo:))]
        fn undo_action(&self, sender: Option<&AnyObject>) {
            self.stamped("undo:", sender, || {
                self.act(MenuAction::Undo, None, false)
            });
        }

        #[unsafe(method(redo:))]
        fn redo_action(&self, sender: Option<&AnyObject>) {
            self.stamped("redo:", sender, || {
                self.act(MenuAction::Redo, None, false)
            });
        }

        #[unsafe(method(cut:))]
        fn cut_action(&self, sender: Option<&AnyObject>) {
            self.stamped("cut:", sender, || {
                self.act(MenuAction::Cut, None, false)
            });
        }

        #[unsafe(method(copy:))]
        fn copy_action(&self, sender: Option<&AnyObject>) {
            self.stamped("copy:", sender, || {
                self.act(MenuAction::Copy, None, false)
            });
        }

        #[unsafe(method(paste:))]
        fn paste_action(&self, sender: Option<&AnyObject>) {
            self.stamped("paste:", sender, || {
                self.act(MenuAction::Paste, None, false)
            });
        }

        #[unsafe(method(selectAll:))]
        fn select_all_action(&self, sender: Option<&AnyObject>) {
            self.stamped("selectAll:", sender, || {
                self.act(MenuAction::SelectAll, None, false)
            });
        }

        /// One of the app's own items: only from an item of the bar, which
        /// sends this action with a tag naming the item ([`bar_item`]), and
        /// only while the window keeps it enabled ([`MenuView::sendable`]).
        #[unsafe(method(kuiCommand:))]
        fn app_action(&self, sender: Option<&AnyObject>) {
            self.stamped("kuiCommand:", sender, || {
                self.act(MenuAction::App, self.sendable(bar_item(sender)), false)
            });
        }

        #[unsafe(method(performMiniaturize:))]
        fn minimize_action(&self, sender: Option<&AnyObject>) {
            self.stamped("performMiniaturize:", sender, || {
                self.window_action(MenuAction::Minimize, sender)
            });
        }

        #[unsafe(method(performClose:))]
        fn close_action(&self, sender: Option<&AnyObject>) {
            self.stamped("performClose:", sender, || {
                self.window_action(MenuAction::Close, sender)
            });
        }

        #[unsafe(method(toggleFullScreen:))]
        fn full_screen_action(&self, sender: Option<&AnyObject>) {
            self.stamped("toggleFullScreen:", sender, || {
                self.window_action(MenuAction::FullScreen, sender)
            });
        }
    }

    unsafe impl NSObjectProtocol for TextView {}

    // SAFETY: NSMenuItemValidation's method, with its signature.
    unsafe impl NSMenuItemValidation for TextView {
        /// Whether the item that sends one of the view's actions is
        /// enabled, from what the view holds (module doc); an item whose
        /// action is not the view's is answered as if the view did not
        /// answer.
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            self.timed_validation(|set_states| {
                let action = item
                    .action()
                    .and_then(|action| MenuAction::of_selector(action.name().to_bytes()));
                action.is_none_or(|action| {
                    let app = (action == MenuAction::App)
                        .then(|| ItemTag::from_tag(item.tag()))
                        .flatten();
                    let text_chord = action == MenuAction::App && item_types_in_text(item);
                    let window = action.is_window()
                        && self
                            .window()
                            .is_some_and(|window| window.validateMenuItem(item));
                    if let Some(checked) = self.check_mark(app) {
                        set_states.set(|| {
                            item.setState(if checked {
                                NSControlStateValueOn
                            } else {
                                NSControlStateValueOff
                            });
                        });
                    }
                    self.retitle(action, item, set_states);
                    self.validate(action, app, text_chord, window)
                })
            })
        }
    }

    unsafe impl NSTextInputClient for TextView {
        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, string: &AnyObject, replacement: NSRange) {
            let (text, _) = string_of(string);
            let continues = self.ivars().marked.replace(0) > 0;
            let replace = self.replace(replacement);
            self.text_callback(TextInputEvent::Insert { text, replace }, continues);
        }

        #[unsafe(method(doCommandBySelector:))]
        fn do_command_by_selector(&self, selector: Sel) {
            let command = selector_command(selector.name().to_bytes());
            match self.ivars().run.get() {
                Some(mut run) => {
                    if !run.selector(command) {
                        tracing::debug!(?selector, "a key's fourth command is dropped");
                    }
                    self.ivars().run.set(Some(run));
                }
                None => {
                    if let Some(command) = command {
                        self.send(TextInputEvent::Command(command), TextFrom::default());
                    }
                }
            }
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(&self, string: &AnyObject, selected: NSRange, replacement: NSRange) {
            let (text, len) = string_of(string);
            let continues = self.ivars().marked.replace(len) > 0;
            let replace = self.replace(replacement);
            self.text_callback(
                TextInputEvent::Mark {
                    text,
                    selected: utf16_range(selected),
                    replace,
                },
                continues,
            );
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            let continues = self.ivars().marked.replace(0) > 0;
            self.text_callback(TextInputEvent::Unmark, continues);
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            let selected = self.ivars().overlay.borrow_mut().selected_range();
            selected.map_or(NSRange::new(not_found(), 0), ns_range)
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            let mut overlay = self.ivars().overlay.borrow_mut();
            let marked = overlay.marked_range();
            match (marked, self.ivars().marked.get()) {
                (Some(marked), _) => ns_range(marked),
                // No field answered yet: the marked text as AppKit set it.
                (None, len) if len > 0 && overlay.prediction().is_none() => {
                    NSRange::new(0, len)
                }
                _ => NSRange::new(not_found(), 0),
            }
        }

        /// Whether `markedRange` names a range: from the same answer,
        /// without counting as a range answer.
        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            let prediction = self.ivars().overlay.borrow().prediction();
            prediction.map_or(self.ivars().marked.get() > 0, |prediction| {
                prediction.marked.is_some()
            })
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn attributed_substring(
            &self,
            range: NSRange,
            actual: *mut NSRange,
        ) -> Option<Retained<NSAttributedString>> {
            self.substring(range, actual)
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes_for_marked_text(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            NSArray::new()
        }

        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect_for_character_range(&self, range: NSRange, actual: *mut NSRange) -> NSRect {
            let first = self.ivars().overlay.borrow().first_rect(utf16_range(range));
            let rect = match first {
                Some((rect, covered)) => {
                    set_actual(actual, covered);
                    ns_rect(rect)
                }
                // No field answered: a zero rect at the screen's origin,
                // and `actual` left as AppKit passed it.
                None => return NSRect::ZERO,
            };
            self.to_screen(rect)
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index_for_point(&self, point: NSPoint) -> NSUInteger {
            let Some(window) = self.window() else {
                return not_found();
            };
            let at = self.convertPoint_fromView(window.convertPointFromScreen(point), None);
            #[allow(clippy::cast_possible_truncation, reason = "a point in a window fits an f32")]
            let at = Point::new(at.x as f32, at.y as f32);
            let index = self.ivars().overlay.borrow_mut().character_index(at);
            index.map_or(not_found(), |index| index as NSUInteger)
        }

        /// The union of the visible selection, on the screen (macOS 14);
        /// a zero rect with no field answered.
        #[unsafe(method(unionRectInVisibleSelectedRange))]
        fn union_rect_in_visible_selected_range(&self) -> NSRect {
            let union = self.ivars().overlay.borrow().selection_union();
            union.map_or(NSRect::ZERO, |rect| self.to_screen(ns_rect(rect)))
        }

        /// The field's visible part, on the screen (macOS 14); the view's
        /// own visible rect, AppKit's default, with no field answered.
        #[unsafe(method(documentVisibleRect))]
        fn document_visible_rect(&self) -> NSRect {
            let visible = self.ivars().overlay.borrow().visible();
            self.to_screen(visible.map_or_else(|| self.visibleRect(), ns_rect))
        }

        /// Where the system's accessory at the caret goes (macOS 14).
        #[unsafe(method(preferredTextAccessoryPlacement))]
        fn preferred_text_accessory_placement(&self) -> NSTextCursorAccessoryPlacement {
            placement(self.ivars().overlay.borrow().accessory())
        }
    }

    // SAFETY: NSTextContent's methods, with their signatures; the content
    // type is a copied string property, which a getter may return fresh.
    unsafe impl NSTextContent for TextView {
        /// A password while the mode is `Password`, else none.
        #[unsafe(method_id(contentType))]
        fn content_type(&self) -> Option<Retained<NSTextContentType>> {
            (self.mode_in_force() == ImeMode::Password).then(|| {
                // SAFETY: AppKit's constant, a static string.
                unsafe { NSTextContentTypePassword }.retain()
            })
        }

        /// Ignored: the mode sets the content type.
        #[unsafe(method(setContentType:))]
        fn set_content_type(&self, _content_type: Option<&NSTextContentType>) {}
    }
);

impl TextView {
    /// Install a text view over `window`'s view, of its size and resizing
    /// with it, and make it first responder (module doc). Install it before
    /// the window's surface, whose Metal layer must stay on top, and
    /// [`shut`](Self::shut) it before the window closes: its input context
    /// does not keep it alive. None when the window is not an AppKit window
    /// or this is not the main thread.
    pub fn install(
        window: &winit::window::Window,
        notes: KeyNotes,
        host: Box<dyn TextHost>,
        slot: ImeSlot,
    ) -> Option<TextViewRef> {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let mtm = MainThreadMarker::new()?;
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        // SAFETY: the borrowed handle keeps `ns_view` a live NSView for this
        // call.
        let winit: &NSView = unsafe { appkit.ns_view.cast().as_ref() };
        Some(Self::install_over(winit, notes, host, slot, mtm))
    }

    /// A text view over `winit`, as [`Self::install`] makes it over a
    /// window's view, for tests that run AppKit headless on the main
    /// thread: over a view in no window, it never takes first responder,
    /// so it answers only what is sent to it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn install_headless(
        winit: &NSView,
        notes: KeyNotes,
        host: Box<dyn TextHost>,
        slot: ImeSlot,
    ) -> Option<TextViewRef> {
        let mtm = MainThreadMarker::new()?;
        Some(Self::install_over(winit, notes, host, slot, mtm))
    }

    /// [`Self::install`]'s body, over winit's view.
    fn install_over(
        winit: &NSView,
        notes: KeyNotes,
        host: Box<dyn TextHost>,
        slot: ImeSlot,
        mtm: MainThreadMarker,
    ) -> TextViewRef {
        let this = Self::alloc(mtm).set_ivars(TextViewIvars {
            winit: Weak::new(winit),
            context: OnceCell::new(),
            host: OnceCell::new(),
            notes,
            slot,
            overlay: RefCell::new(ImeOverlay::new()),
            wake: OnceCell::new(),
            mode: Cell::new(ImeMode::Disabled),
            shut: Cell::new(false),
            secure: SecureInput::new(mtm),
            attributes: Cell::new(None),
            marked: Cell::new(0),
            run: Cell::new(None),
            stopped: Cell::new(KeySet::default()),
            menu_taken: Cell::new(KeySet::default()),
            ceiling_refused: Cell::new(false),
            offered: Cell::new(None),
            taken: Cell::new(0),
            kept: Cell::new(None),
            reclaiming: Cell::new(false),
            asking: Cell::new(false),
            handling: Cell::new(false),
            syncing: Cell::new(false),
            search: Cell::new(None),
            declined: Cell::new(None),
        });
        // SAFETY: NSView's initializer on a fresh allocation.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: winit.bounds()] };
        this.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let context = NSTextInputContext::initWithClient(
            NSTextInputContext::alloc(mtm),
            ProtocolObject::from_ref(&*this),
        );
        let _ = this.ivars().context.set(context);
        let _ = this.ivars().host.set(host);
        let view = Weak::from_retained(&this);
        let _ = this.ivars().wake.set(MainWakeSource::new(move || {
            if let Some(view) = view.load() {
                let _ = view.make_calls();
                view.sync();
            }
        }));
        winit.addSubview(&this);
        if let Some(window) = this.window() {
            // winit set its own view, which would take first responder
            // from this one when the window first shows.
            window.setInitialFirstResponder(Some(&this));
        }
        this.reclaim();
        this
    }

    /// Turn the text system off for good, before the window closes: secure
    /// event input is given back at once, and the input context goes
    /// inactive (it does not keep its view alive) now or, while it has an
    /// event or a snapshot is being taken, as that ends ([`Self::sync`]).
    /// Later snapshots keep the mode `Disabled`.
    pub fn shut(&self) {
        self.ivars().shut.set(true);
        drop(self.ivars().kept.take());
        self.ivars().secure.hold(false);
        self.sync();
    }

    /// The window became key, or resigned key: secure event input follows
    /// (held for a password field in the key window), a key or a press
    /// held across a resign keeps its release, and a key window takes
    /// first responder back if winit's view or the window holds it, and
    /// checks that its Metal layer is still on top.
    pub fn focus_changed(&self, focused: bool) {
        self.ivars()
            .secure
            .hold(secure_wanted(self.mode_in_force(), focused));
        if focused {
            if self.reclaim() {
                tracing::debug!("the text view takes first responder back");
            }
            if !self.layers_in_order() {
                tracing::warn!("the window's Metal layer is not its view's top layer");
            }
        } else {
            self.ivars().stopped.set(KeySet::default());
            self.ivars().menu_taken.set(KeySet::default());
            self.ivars().ceiling_refused.set(false);
            self.ivars().taken.set(0);
            drop(self.ivars().kept.take());
        }
    }

    /// The primary mouse-down of the press held now, taken out: the press
    /// a window drag hands to AppKit (`crate::window::title_bar`). `None`
    /// once its button came up, the window lost key or the view was shut,
    /// for a press the input context took, and after a take.
    pub fn take_kept_down(&self) -> Option<Retained<NSEvent>> {
        self.ivars().kept.take()
    }

    /// Whether the window's Metal layer composites over every other
    /// sublayer of winit's view's layer, this view's among them (module
    /// doc). Check it once the surface is made.
    pub fn layers_in_order(&self) -> bool {
        let Some(root) = self.ivars().winit.load().and_then(|winit| winit.layer()) else {
            return false;
        };
        crate::graphics::metal_layer::window_layer_on_top(&root)
    }

    /// `performKeyEquivalent:`'s own part: a key-down with Command is
    /// offered to the main menu ([`Self::offer_chord`]), `window_key`
    /// saying whether the view's window is key; whether the menu took it.
    /// Any key-down first drops the mark an earlier one left for the main
    /// menu ([`menu_chords::clear_stale`]), so a mark answers only the
    /// key-down that set it; the same key-down entering again (here, or
    /// another window's view) keeps it, unless the view now searches it
    /// ([`Self::offer_chord`]: its own search is never skipped).
    ///
    /// With debug events on, a chord the view declines is stamped from
    /// here (the method's entry) to its return, less the time the view
    /// spent writing its own debug lines (the pass line, the search line),
    /// and kept until the same key-down reaches `keyDown:`
    /// ([`Self::reached`]), which logs its whole dispatch: the view's part
    /// and AppKit's after it (its own search of the menu among it, unless
    /// skipped). A second call for the same key-down keeps the first's
    /// entry and counts the calls.
    fn key_equivalent(&self, event: &NSEvent, window_key: impl FnOnce() -> bool) -> bool {
        menu_chords::clear_stale(event);
        if !chord(event) {
            return false;
        }
        let entry = tracing::enabled!(tracing::Level::DEBUG).then(uptime);
        let how = Cell::new(How::Unoffered);
        let logging = Cell::new(0.0);
        let taken = self.offer_chord(event, window_key(), entry, &how, &logging);
        if let Some(entry) = entry {
            let left = uptime();
            let key = DeclinedKey::of(event);
            let earlier = self
                .ivars()
                .declined
                .get()
                .filter(|declined| declined.key == key);
            self.ivars().declined.set((!taken).then(|| Declined {
                key,
                entry: earlier.map_or(entry, |earlier| earlier.entry.min(entry)),
                left,
                logged: earlier.map_or(0.0, |earlier| earlier.logged) + logging.get(),
                how: how.get(),
                offers: earlier.map_or(1, |earlier| earlier.offers.saturating_add(1)),
                skips: menu_chords::skipped(),
            }));
        }
        taken
    }

    /// Log, with debug events on, the whole dispatch of a chord the view
    /// declined ([`Self::key_equivalent`]) as `event`, the same key-down,
    /// reaches `keyDown:`: from `performKeyEquivalent:`'s entry to here
    /// (`dispatch_micros`), the view's part (`view_micros`) and AppKit's
    /// after it (`after_view_micros`: its own search of the menu unless
    /// skipped, the window's dispatch), how the view declined it (`how`:
    /// passed by for its reason, searched, or not offered), whether the
    /// main menu skipped its search of it (`skipped`), the chord's
    /// characters and modifiers (`mods`, [`mods`]), whether it repeats and
    /// the view's calls for it (`offers`). The view's own debug lines (its
    /// pass line or search line) are timed apart (`log_micros`) and left
    /// out of `dispatch_micros` and `view_micros`, so an arm that writes a
    /// longer line is not charged for it. A chord AppKit's own search took
    /// never reaches `keyDown:`: no line. With debug events off, one `Cell`
    /// take.
    fn reached(&self, event: &NSEvent) {
        let Some(declined) = self.ivars().declined.take() else {
            return;
        };
        let now = uptime();
        if declined.key != DeclinedKey::of(event) {
            return;
        }
        let chars = event
            .charactersIgnoringModifiers()
            .and_then(|chars| utf8_of(&chars, str::to_owned))
            .unwrap_or_default();
        let unlogged = declined.entry + declined.logged;
        tracing::debug!(
            dispatch_micros = micros(unlogged, now),
            view_micros = micros(unlogged, declined.left),
            after_view_micros = micros(declined.left, now),
            log_micros = micros(0.0, declined.logged),
            how = tracing::field::debug(declined.how),
            skipped = menu_chords::skipped() != declined.skips,
            chars = chars.as_str(),
            mods = mods(event),
            repeat = event.isARepeat(),
            offers = declined.offers,
            "a chord the view declined reached keyDown:"
        );
    }

    /// Offer the Command key-down `event` to the main menu
    /// ([`MenuView::offer`]), `window_key` whether the view's window is
    /// key; whether the menu took it. `how` is told what the view did when
    /// it offered: passed the chord by, or searched the menu; `logging`
    /// gains the seconds the view spent writing its own debug lines.
    ///
    /// The menu is searched only for a chord its live items could take
    /// ([`menu_chords::gate`], F-564; unless the dev switch turned the
    /// prefilter off, [`menu_chords::prefilter`]): one no item holds, or
    /// held only by one of the app's items the view validates off (route
    /// item 9), is passed by with no search. A passed chord whose two
    /// strings are fixed keys (Cmd-Left, Cmd-Delete) is marked
    /// ([`menu_chords::pass`]), here and only here, so the main menu skips
    /// its own search of it too; any other passed chord AppKit's own search
    /// after the view still sees. A chord the view searches first drops
    /// any mark ([`menu_chords::clear`]), so the view's own search, which
    /// runs through the main menu's override, is never skipped. A new main
    /// menu is searched, then walked ([`menu_chords::walked`]). With debug
    /// events on, a passed-by chord logs one line with the view's time for
    /// it, from `start` (`performKeyEquivalent:`'s entry).
    fn offer_chord(
        &self,
        event: &NSEvent,
        window_key: bool,
        start: Option<f64>,
        how: &Cell<How>,
        logging: &Cell<f64>,
    ) -> bool {
        self.offer(event.keyCode(), key_down(event), true, window_key, || {
            let app = NSApplication::sharedApplication(MainThreadMarker::from(self));
            let Some(menu) = app.mainMenu() else {
                return false;
            };
            let gated = if menu_chords::prefilter() {
                menu_chords::gate(&menu, event, |tag, text_chord| {
                    self.validate(MenuAction::App, Some(tag), text_chord, false)
                })
            } else {
                Gated {
                    open: menu_chords::is_open(),
                    ..Gated::unread(Gate::Search, Chord::of(event))
                }
            };
            how.set(match gated.gate {
                Gate::Pass(why) => How::Passed(why),
                Gate::Search | Gate::Prime => How::Searched,
            });
            let search = |prime| {
                let menu = Searched {
                    app: &app,
                    menu: &menu,
                    gated: &gated,
                };
                search_menu(menu, event, &self.ivars().search, prime, logging)
            };
            match gated.gate {
                Gate::Pass(why) => {
                    // The offer runs only in the key window; said again
                    // here, where the mark is set.
                    if gated.fixed && window_key {
                        menu_chords::pass(event);
                    }
                    passed_by(event, why, start, logging);
                    false
                }
                // The view's own search is never skipped: a mark the same
                // key-down left at an earlier entry, when the gate passed
                // it by, is dropped first (council c1, C1).
                Gate::Search => {
                    menu_chords::clear();
                    search(false)
                }
                Gate::Prime => {
                    menu_chords::clear();
                    let taken = search(true);
                    menu_chords::walked(&menu);
                    taken
                }
            }
        })
    }

    /// Run the view's action `selector` for `sender`, stamped for the menu
    /// search's debug line when it runs inside one ([`search_menu`]): its
    /// start and end (read right after `run`, so the title's read is in
    /// the span after the action), what the view decided (a held app
    /// chord's swallowed repeat decides `Nothing`), and the item's title.
    /// The first action of a search is kept. With debug events off, `run`
    /// alone: no clock read.
    fn stamped(
        &self,
        selector: &'static str,
        sender: Option<&AnyObject>,
        run: impl FnOnce() -> Act,
    ) {
        if !tracing::enabled!(tracing::Level::DEBUG) {
            run();
            return;
        }
        let Some(mut probe) = self.ivars().search.take() else {
            run();
            return;
        };
        let at = uptime();
        let act = run();
        let end = uptime();
        if probe.action.is_none() {
            let item = sender
                .and_then(AnyObject::downcast_ref::<NSMenuItem>)
                .map(|item| utf8_of(&item.title(), str::to_owned).unwrap_or_default());
            probe.action = Some(ActionStamp {
                at,
                end,
                selector,
                act,
                item,
            });
        }
        self.ivars().search.set(Some(probe));
    }

    /// Run the view's validation of a menu item, counted and timed for the
    /// menu search's debug line when it runs inside one ([`search_menu`]),
    /// so the line tells the view's own time from AppKit's. `run` is handed
    /// the stamp for a check mark's `setState:` ([`SetStates::set`]), so
    /// the line also tells that call's share (PR 5 route item 10). With
    /// debug events off, `run` alone: no clock read.
    fn timed_validation(&self, run: impl FnOnce(&SetStates) -> bool) -> bool {
        let unstamped = SetStates(Cell::new(None));
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return run(&unstamped);
        }
        let Some(mut probe) = self.ivars().search.take() else {
            return run(&unstamped);
        };
        let set_states = SetStates(Cell::new(Some((0, 0.0))));
        let at = uptime();
        let valid = run(&set_states);
        probe.validations = probe.validations.saturating_add(1);
        probe.validating += uptime() - at;
        if let Some((count, time)) = set_states.0.get() {
            probe.set_states = probe.set_states.saturating_add(count);
            probe.setting += time;
        }
        self.ivars().search.set(Some(probe));
        valid
    }

    /// `validateMenuItem:` as the view's offer of `event` runs it, the
    /// chord path (an offer started around the one validation, its flag
    /// then put back), for tests that count and time it headless.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn validate_offering(&self, event: &NSEvent, item: &NSMenuItem) -> bool {
        let held = self.offered().get();
        let valid: bool = {
            let _offer = Offering::start(self.offered(), key_down(event));
            // SAFETY: the view's own `validateMenuItem:`, with its
            // signature: an item in, a `BOOL` out.
            unsafe { msg_send![self, validateMenuItem: item] }
        };
        self.offered().set(held);
        valid
    }

    /// Retitle `item` from the window's run-time titles as the menu opens
    /// ([`menu_titles::retitle`]): Undo, Redo and an app's item, never on a
    /// typed chord's path: not while a view's offer of a chord to the menu
    /// runs on this thread ([`in_offer`]: its own search, the item it fires
    /// itself, `menu_fire`, and the action's whole run, also after
    /// [`MenuView::act`] took the offered key-down), nor inside AppKit's
    /// own key search of the main menu after the view declined
    /// ([`menu_chords::searching`]), so a typed chord makes no title call.
    /// The `setTitle:` is timed as the check marks' `setState:` are.
    fn retitle(&self, action: MenuAction, item: &NSMenuItem, set_states: &SetStates) {
        let retitles = matches!(
            action,
            MenuAction::Undo | MenuAction::Redo | MenuAction::App
        );
        if !retitles || in_offer() || menu_chords::searching() {
            return;
        }
        if let Some(titles) = MenuView::titles(self) {
            menu_titles::retitle(titles, item, |title| {
                set_states.set(|| item.setTitle(title));
            });
        }
    }

    /// `performKeyEquivalent:`'s offer, with the view's window taken as
    /// key, for tests that run AppKit headless: the view is in no window.
    /// Whether the menu took `event`; false for a key-down without Command.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn offer_as_key(&self, event: &NSEvent) -> bool {
        self.key_equivalent(event, || true)
    }

    /// One of the window's actions, from `sender`: passed on to the window
    /// when it can do what the sender asks (its own validation of the
    /// item says so), else a beep ([`MenuView::act`], which ends an offer
    /// before the window acts). Returns what the view decided, which
    /// [`Self::stamped`] keeps for the menu search's debug line.
    fn window_action(&self, action: MenuAction, sender: Option<&AnyObject>) -> Act {
        let window = self.window();
        let item = sender.and_then(AnyObject::downcast_ref::<NSMenuItem>);
        let can = window
            .as_deref()
            .is_some_and(|window| item.is_none_or(|item| window.validateMenuItem(item)));
        let act = self.act(action, None, can);
        if act != Act::Window {
            return act;
        }
        if let Some(window) = window {
            match action {
                MenuAction::Minimize => window.performMiniaturize(sender),
                MenuAction::Close => window.performClose(sender),
                MenuAction::FullScreen => window.toggleFullScreen(sender),
                _ => {}
            }
        }
        act
    }

    /// The input context, while the mode in force is not `Disabled`
    /// (`text_on`).
    fn text_context(&self) -> Option<&Retained<NSTextInputContext>> {
        self.text_on().then(|| self.ivars().context.get()).flatten()
    }

    /// The mode applied, or `Disabled` once shut: a shut that waits for
    /// the input context's event, or for the take in progress, already
    /// turns the context and the content type off ([`Self::shut`]).
    fn mode_in_force(&self) -> ImeMode {
        in_force(self.ivars().mode.get(), self.ivars().shut.get())
    }

    /// A text callback: recorded on the key-down that raised it, if any,
    /// and sent, with that key's modifiers and whether it `continues` the
    /// composition the view held before it.
    fn text_callback(&self, input: TextInputEvent, continues: bool) {
        let run = self.ivars().run.get();
        if let Some(mut run) = run {
            run.text();
            self.ivars().run.set(Some(run));
        }
        let key = run.map(|run| run.modifiers);
        self.send(
            input,
            TextFrom {
                key,
                at: None,
                continues,
            },
        );
    }

    /// Send `input`, unless the mode is `Disabled`: AppKit has no input
    /// context to raise it from then, so it is a stray.
    fn send(&self, input: TextInputEvent, from: TextFrom) {
        if self.ivars().mode.get() == ImeMode::Disabled {
            // Its kind and length only: it may be a password's.
            let (kind, bytes) = shape(&input);
            tracing::debug!(
                kind,
                bytes,
                "a text input with the text system off is dropped"
            );
            // No composition goes on with the text system off: the next
            // input after it comes back starts its own.
            self.ivars().marked.set(0);
            self.ivars().overlay.borrow_mut().discarded();
            return;
        }
        if let Some(host) = self.ivars().host.get() {
            let held = input.clone();
            let entry = host.send(input, from);
            let mut overlay = self.ivars().overlay.borrow_mut();
            debug_assert!(
                overlay.snapshot().seq < entry.seq,
                "the UI thread read past the text inputs sent"
            );
            overlay.sent(entry, &held);
        }
    }

    /// What the UI thread signals after a store this view must act on
    /// before its next turn ([`crate::app::ime_slot::ImeSlotTx::wake`]).
    pub fn ime_wake(&self) -> Arc<dyn ImeWake> {
        let source = self.ivars().wake.get();
        source.expect("set at install").wake()
    }

    /// The window moved, or its scale changed: the characters' rects moved
    /// on the screen with no new snapshot, so the input method asks for
    /// them again.
    pub fn window_moved(&self) {
        if let Some(context) = self.text_context() {
            context.invalidateCharacterCoordinates();
        }
    }

    /// Hand `event` to the input context, with `run` as the key the text
    /// system has meanwhile; whether it took the event, and the run as it
    /// came back. A turn of the run loop while it has the event (the input
    /// method's round trip can run one) takes no snapshot, and the
    /// outermost call takes it on the return, once the run is over, outside
    /// the text callbacks. A nested call restores the outer one's run.
    fn handle(
        &self,
        context: &NSTextInputContext,
        event: &NSEvent,
        run: Option<KeyRun>,
    ) -> (bool, Option<KeyRun>) {
        let outer_run = self.ivars().run.replace(run);
        let outer = self.ivars().handling.replace(true);
        let took = context.handleEvent(event);
        self.ivars().handling.set(outer);
        let run = self.ivars().run.replace(outer_run);
        if !outer {
            // Also applies a shut that came while the context had it.
            self.sync();
        }
        (took, run)
    }

    /// Take the UI thread's latest snapshot (`take_snapshot`), then apply
    /// a shut. With nothing new and no shut it costs one atomic
    /// load. While the input context has an event it takes nothing: the
    /// view's `handle` takes it on the return. A sync inside a take's own
    /// AppKit calls (a run-loop turn they run) takes nothing either: the
    /// outer one takes what came meanwhile before it returns.
    pub fn sync(&self) {
        if self.ivars().handling.get() || self.ivars().syncing.replace(true) {
            return;
        }
        while let Some(snapshot) = self.ivars().slot.take() {
            self.take_snapshot(&snapshot);
        }
        if self.ivars().shut.get() {
            self.apply_mode(ImeMode::Disabled, false);
        }
        self.ivars().syncing.set(false);
    }

    /// While text is marked, offer a mouse down to the input context; true
    /// when it took the press, whose drags and release are then dropped.
    fn context_took(&self, event: &NSEvent) -> bool {
        if self.ivars().marked.get() == 0 {
            return false;
        }
        // The focus may have left the text since the last key: a mode gone
        // `Disabled`, or a snapshot that ended the composition, discards
        // the marked text.
        self.sync();
        if self.ivars().marked.get() == 0 {
            return false;
        }
        let Some(context) = self.text_context().cloned() else {
            return false;
        };
        let (took, _) = self.handle(&context, event, None);
        if took {
            let bit = button_bit(event.buttonNumber());
            self.ivars().taken.set(self.ivars().taken.get() | bit);
        }
        took
    }

    /// Whether `event`, a drag or (`up`) a release, belongs to a press the
    /// input context took; a release ends it.
    fn taken_press(&self, event: &NSEvent, up: bool) -> bool {
        let bit = button_bit(event.buttonNumber());
        let taken = self.ivars().taken.get();
        if taken & bit == 0 {
            return false;
        }
        if up {
            self.ivars().taken.set(taken & !bit);
        }
        true
    }

    /// Forward an accessibility query to winit's view. Asked again inside
    /// it (winit's view asking its subviews, this one among them), the
    /// answer is winit's view.
    fn ask_winit(
        &self,
        ask: impl FnOnce(&NSView) -> Option<Retained<AnyObject>>,
    ) -> Option<Retained<AnyObject>> {
        let winit = self.ivars().winit.load()?;
        if self.ivars().asking.replace(true) {
            return Some(Retained::into_super(Retained::into_super(
                Retained::into_super(winit),
            )));
        }
        let answer = ask(&winit);
        self.ivars().asking.set(false);
        answer
    }

    /// Take first responder on the next main-loop turn, once; a shut view
    /// takes it no more.
    fn reclaim_later(&self) {
        if self.ivars().shut.get() || self.ivars().reclaiming.replace(true) {
            return;
        }
        // SAFETY: NSObject's method from NSRunLoop.h, with its signature;
        // the selector is this class's own, which takes one object.
        let () = unsafe {
            msg_send![
                self,
                performSelector: sel!(kuiTakeFirstResponder:),
                withObject: None::<&AnyObject>,
                afterDelay: 0.0_f64,
            ]
        };
    }

    /// Take first responder now if winit's view or the window holds it,
    /// and activate the input context in a key window while the mode is
    /// not `Disabled` (`activate_then_check`: the activation runs outside
    /// a take); whether it took it. A shut view takes nothing.
    fn reclaim(&self) -> bool {
        if self.ivars().shut.get() {
            return false;
        }
        let Some(window) = self.window() else {
            return false;
        };
        let holder = first_responder(&window);
        let winit = self.ivars().winit.load();
        let winit = winit.as_deref().map(|view| address(view.as_ref()));
        let lost = holder
            .is_none_or(|holder| Some(holder) == winit || holder == address((*window).as_ref()));
        if !lost {
            return false;
        }
        // The snapshot first: its mode says whether there is a context to
        // activate, and AppKit reads `inputContext` as the view takes first
        // responder. Its mode, turning on here, activates nothing yet: the
        // view is not first responder.
        self.sync();
        if !window.makeFirstResponder(Some(self.as_ref())) {
            return false;
        }
        if window.isKeyWindow() && self.text_on() {
            self.activate_then_check();
        }
        true
    }

    /// AppKit's replacement range, unless it is none (`NSNotFound`), with
    /// the `foreign` the view's last range answer came from.
    fn replace(&self, replacement: NSRange) -> Option<ImeReplace> {
        (replacement.location != not_found()).then(|| ImeReplace {
            range: utf16_range(replacement),
            foreign: self.ivars().overlay.borrow().answered(),
        })
    }

    /// The text in `range` that the snapshot's window holds, with the
    /// inputs in flight, at the field's font size; `actual` gets the range
    /// it covers. None outside the window, with no text focus, and for a
    /// password.
    fn substring(
        &self,
        range: NSRange,
        actual: *mut NSRange,
    ) -> Option<Retained<NSAttributedString>> {
        if self.ivars().mode.get() == ImeMode::Password {
            return None;
        }
        let mut overlay = self.ivars().overlay.borrow_mut();
        let font_size = overlay.snapshot().text.as_ref()?.font_size;
        let (units, covered) = overlay.substring(utf16_range(range))?;
        let string = of_units(units);
        set_actual(actual, covered);
        drop(overlay);
        let attributes = self.attributes(font_size);
        // SAFETY: NSAttributedString's initializer on a fresh allocation,
        // with a string and a dictionary of attributes.
        Some(unsafe {
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                &string,
                Some(&attributes),
            )
        })
    }

    /// The owed host calls ([`TextHost::make_calls`]); the number of the
    /// last clipboard write taken, 0 with no host.
    fn make_calls(&self) -> u32 {
        self.ivars().host.get().map_or(0, |host| host.make_calls())
    }

    /// `rect`, in this view's coordinates, on the screen; as it is with no
    /// window.
    fn to_screen(&self, rect: NSRect) -> NSRect {
        self.window().map_or(rect, |window| {
            window.convertRectToScreen(self.convertRect_toView(rect, None))
        })
    }

    /// The substring's attributes at `font_size` ([`attributes_at`]).
    fn attributes(&self, font_size: f32) -> Retained<Attributes> {
        attributes_at(&self.ivars().attributes, font_size)
    }
}

/// The view as its mode change sees it: the state the change reads
/// and writes, and the calls it makes into AppKit, the window, secure event
/// input and the field. The change itself is this trait's provided methods,
/// written once: [`TextView`] makes the calls over AppKit, and the tests make
/// them with a fake whose calls run what a run-loop turn inside AppKit's may
/// (the window made key or resigned, the view shut, a snapshot taken), so
/// they run the shipped bodies in the shipped order. Static dispatch only:
/// the view's calls compile as they did inline.
trait ModeView {
    /// The mode the view routes by: the latest snapshot's, `Disabled` once
    /// shut.
    fn mode(&self) -> &Cell<ImeMode>;
    /// The marked text's length in UTF-16 units, as AppKit last set it.
    fn marked(&self) -> &Cell<usize>;
    /// The answers.
    fn overlay(&self) -> &RefCell<ImeOverlay>;
    /// The view was shut ([`TextView::shut`]).
    fn is_shut(&self) -> bool;
    /// The input context exists (made at install).
    fn has_context(&self) -> bool;
    /// Whether the window is key, and the view its first responder.
    fn key_and_first(&self) -> (bool, bool);
    /// Hold secure event input, or give it back ([`SecureInput::hold`]).
    fn hold(&self, on: bool);
    /// Send `input` to the field, as a text callback's is sent.
    fn tell(&self, input: TextInputEvent, from: TextFrom);
    /// The input context's `discardMarkedText`.
    fn discard_marked(&self);
    /// The input context's `deactivate`.
    fn deactivate(&self);
    /// Limit the input context to the Roman input sources (`true`), or
    /// lift the limit (`allowedInputSourceLocales`).
    fn set_roman(&self, roman: bool);
    /// The input context's `activate`.
    fn activate(&self);
    /// The input context's `invalidateCharacterCoordinates`.
    fn invalidate_rects(&self);

    /// The input context answers: it exists and the mode in force is not
    /// `Disabled` (the view's `inputContext`).
    fn text_on(&self) -> bool {
        self.has_context() && in_force(self.mode().get(), self.is_shut()) != ImeMode::Disabled
    }

    /// Route keys by `mode`, the snapshot's just taken, or `Disabled` once
    /// shut ([`ImeMode`], [`mode_steps`], module doc); whether the mode in
    /// force changed. `ended`: the snapshot's barrier ended the view's
    /// composition, so the field ended its own. Called from
    /// [`TextView::sync`] only, never while the input context has an
    /// event, so never inside a text callback; the overlay already answers
    /// from the snapshot, so queries the activation makes answer for the
    /// new owner. A run-loop turn inside its AppKit calls may shut the view
    /// or move the window's key status, so it reads both after them: a shut
    /// that comes then holds nothing and activates nothing, and a window
    /// that resigned key then holds no secure input. Its activation reads
    /// them back too ([`Self::activate_then_check`]).
    fn apply_mode(&self, mode: ImeMode, ended: bool) -> bool {
        let mode = in_force(mode, self.is_shut());
        let was = self.mode().replace(mode);
        if !self.has_context() {
            return was != mode;
        }
        let Some(steps) = mode_steps(was, mode) else {
            return false;
        };
        if steps.leave {
            let marked = self.marked().replace(0) > 0;
            if marked {
                self.discard_marked();
            }
            self.overlay().borrow_mut().discarded();
            if tells(steps, marked, ended) {
                // It continues the composition it ends: when the focus has
                // moved on meanwhile, the barrier the move raised ends it,
                // and it never reaches the new owner (kui-core's fate rule,
                // `TextEntry::ended_by`).
                self.tell(
                    cancelled(),
                    TextFrom {
                        key: None,
                        at: None,
                        continues: true,
                    },
                );
            }
            self.deactivate();
        }
        if let Some(roman) = steps.roman {
            self.set_roman(roman);
        }
        let mode = in_force(mode, self.is_shut());
        let (key, first) = self.key_and_first();
        self.hold(secure_wanted(mode, key));
        if activates(mode, key, first) {
            self.activate_then_check();
        }
        true
    }

    /// Take `snapshot`: its mode is applied first, so every AppKit call
    /// after it answers by the new mode. A mode change discards the
    /// composition and turns the input context off, on, or both, so the
    /// input method asks for the characters anew once it is on; with the
    /// mode unchanged, a composition the snapshot's barrier ended is
    /// discarded, and the input method is asked to ask for the characters'
    /// rects again.
    fn take_snapshot(&self, snapshot: &ImeSnapshot) {
        let took = self.overlay().borrow_mut().take(*snapshot);
        if self.apply_mode(snapshot.mode(), took.discard) {
            return;
        }
        if took.discard {
            let marked = self.marked().replace(0) > 0;
            if marked && self.text_on() {
                self.discard_marked();
            }
        }
        if took.changed && self.text_on() {
            self.invalidate_rects();
        }
    }

    /// Activate the input context, then read the mode and the window back:
    /// a run-loop turn inside the activation may shut the view, move the
    /// window's key status or its first responder, or (outside a take, as
    /// `reclaim`'s is) take a snapshot that turns the text system off, and
    /// the context then goes inactive again. It stays active only while
    /// [`activates`] holds.
    fn activate_then_check(&self) {
        self.activate();
        let (key, first) = self.key_and_first();
        if !activates(in_force(self.mode().get(), self.is_shut()), key, first) {
            self.deactivate();
        }
    }
}

impl ModeView for TextView {
    fn mode(&self) -> &Cell<ImeMode> {
        &self.ivars().mode
    }

    fn marked(&self) -> &Cell<usize> {
        &self.ivars().marked
    }

    fn overlay(&self) -> &RefCell<ImeOverlay> {
        &self.ivars().overlay
    }

    fn is_shut(&self) -> bool {
        self.ivars().shut.get()
    }

    fn has_context(&self) -> bool {
        self.ivars().context.get().is_some()
    }

    fn key_and_first(&self) -> (bool, bool) {
        let window = self.window();
        let key = window.as_ref().is_some_and(|window| window.isKeyWindow());
        let first = window
            .is_some_and(|window| first_responder(&window) == Some(address((**self).as_ref())));
        (key, first)
    }

    fn hold(&self, on: bool) {
        self.ivars().secure.hold(on);
    }

    fn tell(&self, input: TextInputEvent, from: TextFrom) {
        self.send(input, from);
    }

    fn discard_marked(&self) {
        if let Some(context) = self.ivars().context.get() {
            context.discardMarkedText();
        }
    }

    fn deactivate(&self) {
        if let Some(context) = self.ivars().context.get() {
            context.deactivate();
        }
    }

    fn set_roman(&self, roman: bool) {
        if let Some(context) = self.ivars().context.get() {
            context.setAllowedInputSourceLocales(roman.then(roman_locales).as_deref());
        }
    }

    fn activate(&self) {
        if let Some(context) = self.ivars().context.get() {
            context.activate();
        }
    }

    fn invalidate_rects(&self) {
        if let Some(context) = self.ivars().context.get() {
            context.invalidateCharacterCoordinates();
        }
    }
}

/// The view as its menu actions see it ([`menu_actions`]): the state they
/// read and write, and the calls they make. The actions themselves are this
/// trait's provided methods, written once: [`TextView`] makes the calls over
/// AppKit and the window's channel, and the tests make them with a fake
/// whose menu calls back into them as AppKit's does, so they run the
/// shipped bodies in the shipped order. Static dispatch only.
trait MenuView: ModeView {
    /// The key-down being offered to the menu, while an offer is in
    /// progress ([`Self::offer`]).
    fn offered(&self) -> &Cell<Option<KeyDown>>;
    /// The keys whose key-ups are dropped.
    fn stopped(&self) -> &Cell<KeySet>;
    /// The keys whose press the menu took.
    fn menu_taken(&self) -> &Cell<KeySet>;
    /// A Paste was refused at the host's ceiling ([`PASTE_CEILING`]) in
    /// the press held now: its repeats are refused with no read, until a
    /// fresh press of any key, the menu's ([`Self::act`]) or a typed one
    /// ([`Self::menu_repeat`]), or until the window resigns key.
    fn ceiling_refused(&self) -> &Cell<bool>;
    /// The input context has an event.
    fn handling(&self) -> bool;
    /// Take the UI thread's latest snapshot ([`TextView::sync`]).
    fn latest(&self);
    /// The key-down AppKit is dispatching, if it is dispatching one
    /// (`NSApp.currentEvent`).
    fn current_key(&self) -> Option<KeyDown>;
    /// Send `command` down the window's channel with `text`, a Paste's
    /// mark `seen` and whether a key `repeat` raised it, stamped with `key`
    /// ([`TextHost::command`]).
    fn command(
        &self,
        command: Command,
        text: String,
        seen: u32,
        repeat: bool,
        key: Option<KeyTime>,
    );
    /// The text on the pasteboard ([`TextHost::read_clipboard`]).
    fn read_clipboard(&self) -> Option<String>;
    /// Make the window's owed host calls ([`TextHost::make_calls`]), so a
    /// Cut or a Copy the window's thread has handed over reaches the
    /// pasteboard before a Paste reads it. Returns the number of the last
    /// clipboard write the host has taken, read after the calls.
    fn owed_calls(&self) -> u32;
    /// Sound the system's beep.
    fn beep(&self);
    /// Tell the window the menu took the press of the key-down at `at`
    /// ([`TextHost::menu_took`]).
    fn menu_took(&self, at: KeyTime);
    /// The window's menu words ([`TextHost::commands`]); none before the
    /// host is set.
    fn commands(&self) -> Option<&CommandWords>;
    /// The window's run-time menu titles ([`TextHost::titles`]); none
    /// before the host is set.
    fn titles(&self) -> Option<&MenuTitles>;

    /// Whether the item that sends `action` is enabled
    /// ([`menu_actions::enabled`]): by the mode and the selection the view
    /// holds, with no snapshot taken, for an app's item `app` by the
    /// enabled bit the window published for it, and for Undo and Redo at
    /// rest by the window's history bits (one relaxed load; none while the
    /// view offers a chord, and none before the host is set).
    /// `text_chord`: the item's chord is one a text field types; `window`:
    /// the window's own answer.
    fn validate(
        &self,
        action: MenuAction,
        app: Option<ItemTag>,
        text_chord: bool,
        window: bool,
    ) -> bool {
        let shut = self.is_shut();
        let mode = in_force(self.mode().get(), shut);
        let selection = matches!(action, MenuAction::Cut | MenuAction::Copy)
            && mode == ImeMode::Text
            && self
                .overlay()
                .borrow()
                .prediction()
                .is_some_and(|prediction| !prediction.selected.is_empty());
        let app_enabled =
            app.is_none_or(|tag| self.commands().is_none_or(|words| words.enabled(tag)));
        // Offered, Undo and Redo answer yes whatever the history says: the
        // chord's path reads no history bit.
        let offering = self.offered().get().is_some();
        let history = !offering
            && matches!(action, MenuAction::Undo | MenuAction::Redo)
            && self
                .titles()
                .is_some_and(|titles| titles.history(action == MenuAction::Undo));
        let state = ItemState {
            mode,
            shut,
            selection,
            offering,
            text_chord,
            window,
            app_enabled,
            history,
        };
        menu_actions::enabled(action, state)
    }

    /// The check mark the app's item `app` shows, by the checked bit the
    /// window published for it; `None` for an item that is not checkable,
    /// whose state the view leaves alone. One relaxed load of the checked
    /// word for a checkable item, none for any other; with
    /// [`Self::validate`]'s load of the enabled word, a validation loads
    /// each word at most once (PR 5 route item 5).
    fn check_mark(&self, app: Option<ItemTag>) -> Option<bool> {
        let tag = app.filter(|tag| tag.checkable.is_some())?;
        self.commands()?.checked(tag)
    }

    /// The command the app's item `app` sends as its action runs: `None`
    /// for no item of the bar, and for an item the window disabled after
    /// the menu validated it (a menu left open across the change), so a
    /// click obeys the enabled bit as a typed chord does. One relaxed load
    /// of the enabled word for a gated item, none for any other.
    fn sendable(&self, app: Option<ItemTag>) -> Option<CommandId> {
        let tag = app?;
        self.commands()
            .is_none_or(|words| words.enabled(tag))
            .then_some(tag.id)
    }

    /// Run `action` ([`menu_actions::act`]), `app` the app's item its
    /// sender names and `window` whether the window can do it: the offer
    /// ends first, so a loop the action runs never validates as one, then
    /// the latest snapshot is taken, then the state is checked; a refusal
    /// beeps (not for a repeat), and a command commits the composition
    /// first when it edits. Returns what was decided; the caller passes a
    /// window's action on.
    ///
    /// The key-down that raised it is the one offered, kept as the offer
    /// started; outside an offer (AppKit's own search of the menu, after
    /// the view's offer declined, or a click) the one AppKit is
    /// dispatching, if any. The commit's unmark and the command both carry
    /// its OS time, so they keep it, in order.
    ///
    /// A Paste reads the pasteboard here, on the main thread, before
    /// anything else: the window's thread never waits on the pasteboard,
    /// and the text goes down the channel with the command. The window's
    /// owed host calls are made first, so a Cut or a Copy its thread has
    /// handed over is on the pasteboard before the read (one atomic load
    /// when none is owed), and the number of the last write the host took
    /// is sampled then, between the calls and the read: the Paste carries
    /// it (`seen`), so the window pastes its own newer write when one had
    /// not reached the host yet. A pasteboard with no text refuses it, as
    /// an item that cannot act: a beep (not for a repeat), no command, and
    /// the composition left alone; so does a text longer than
    /// [`kui_types::PASTE_CEILING`], whose size is logged for the press,
    /// and the repeats of a press refused so are refused with no owed calls
    /// and no read, until a fresh press ([`Self::ceiling_refused`]).
    fn act(&self, action: MenuAction, app: Option<CommandId>, window: bool) -> Act {
        let key = self.offered().take().or_else(|| self.current_key());
        self.latest();
        let shut = self.is_shut();
        let repeat = key.is_some_and(|key| key.repeat);
        let at = key.map(|key| key.at);
        let state = ActState {
            mode: in_force(self.mode().get(), shut),
            shut,
            marked: self.marked().get() > 0,
            handling: self.handling(),
            repeat,
            app,
            window,
        };
        let mut act = menu_actions::act(action, state);
        // A fresh press ends the hold a ceiling refusal was made in,
        // whatever its command.
        if !repeat {
            self.ceiling_refused().set(false);
        }
        // A Paste's text, read before the commit: a pasteboard with no text
        // refuses it with the composition left alone.
        let mut text = String::new();
        let mut seen = 0;
        if let Act::Send {
            command: Command::Paste,
            ..
        } = act
        {
            if self.ceiling_refused().get() {
                // The held press was refused at the ceiling: its repeats
                // are too, with no owed calls and no read.
                act = Act::Refuse;
            } else {
                seen = self.owed_calls();
                match self.read_clipboard() {
                    Some(pasted) if pasted.len() > PASTE_CEILING => {
                        if !repeat {
                            tracing::warn!(
                                bytes = pasted.len(),
                                ceiling = PASTE_CEILING,
                                "a paste past the host's ceiling was refused"
                            );
                        }
                        self.ceiling_refused().set(true);
                        act = Act::Refuse;
                    }
                    Some(pasted) => text = pasted,
                    None => act = Act::Refuse,
                }
            }
        }
        match act {
            Act::Refuse if !repeat => self.beep(),
            Act::Send { command, commit } => {
                if commit {
                    // As Cmd-period's cancel, but the text stays: discarding
                    // calls nothing back, and the unmark continues the
                    // composition it ends.
                    self.discard_marked();
                    self.marked().set(0);
                    self.tell(
                        TextInputEvent::Unmark,
                        TextFrom {
                            key: None,
                            at,
                            continues: true,
                        },
                    );
                }
                self.command(command, text, seen, repeat, at);
            }
            Act::Refuse | Act::Nothing | Act::Window => {}
        }
        act
    }

    /// Offer `key`, a key-down of `code`, to the menu, which `menu` asks
    /// ([`menu_actions::offers`]); whether the menu took it. `command`:
    /// Command is held; `window_key`: the view's window is key. With both,
    /// the latest snapshot is taken first, as `keyDown:` takes it: the
    /// menu validates by the focus the UI thread last published. The
    /// offer keeps `key` for the action it runs ([`Self::act`]) and ends on
    /// every way out of `menu`. Every press the menu took, repeats
    /// included, is told to the window with the key-down's time
    /// ([`Self::menu_took`]), after whatever its item did: an item that
    /// refused, a window's action, an app item's repeat and AppKit's own
    /// items (Hide Others, Quit) send no command, and the window would
    /// otherwise never learn of the press. A first press the menu took is
    /// the menu's: its key-up is dropped (`stopped`), and so are its repeats
    /// (`menu_taken`, [`Self::menu_repeat`]). A repeat it took leaves the
    /// press with the side that took its first key-down, so a press winit
    /// reported keeps its release. An action that made the window resign
    /// key (Minimize, Hide) cleared both sets before they are set here:
    /// the bits then wait on a window that is not key, and fail open (a
    /// fresh press of the key clears them).
    fn offer(
        &self,
        code: u16,
        key: KeyDown,
        command: bool,
        window_key: bool,
        menu: impl FnOnce() -> bool,
    ) -> bool {
        if command && window_key {
            self.latest();
        }
        let state = OfferState {
            command,
            window_key,
            offering: self.offered().get().is_some(),
            shut: self.is_shut(),
        };
        if !menu_actions::offers(state) {
            return false;
        }
        let taken = {
            let _offer = Offering::start(self.offered(), key);
            menu()
        };
        if !taken {
            return false;
        }
        self.menu_took(key.at);
        if !key.repeat {
            for keys in [self.stopped(), self.menu_taken()] {
                let mut held = keys.get();
                held.insert(code);
                keys.set(held);
            }
        }
        true
    }

    /// Whether a key-down of `code` that reached `keyDown:` is dropped, as
    /// a repeat of a press the menu took ([`KeySet::menu_drops`]). A fresh
    /// press ends the hold a ceiling refusal was made in
    /// ([`Self::ceiling_refused`]).
    fn menu_repeat(&self, code: u16, repeat: bool) -> bool {
        if !repeat {
            self.ceiling_refused().set(false);
        }
        let mut taken = self.menu_taken().get();
        let drops = taken.menu_drops(code, repeat);
        self.menu_taken().set(taken);
        drops
    }

    /// Route a key-down of `code` that reached `keyDown:`, `modifiers`
    /// reading the ones held, which only a key handed to the input context
    /// needs (module doc, "A key-down"). A repeat of a press the menu took
    /// is dropped ([`Self::menu_repeat`]). Then, after the latest snapshot,
    /// with no text focus the key goes to winit whole, unless it repeats a
    /// press the text system used; otherwise `hand` gives it to the input
    /// context with a fresh run and returns whether the context took it and
    /// the run as it came back, and the run's route ([`KeyRun::route`])
    /// sends it on with its note, whole, or nowhere: the text system used
    /// it, and its key-up is dropped ([`KeySet::used`]). `forward` hands it
    /// to winit's `keyDown:`, with the note when there is one; a forwarded
    /// press is winit's, and its key-up goes too.
    fn route_key_down(
        &self,
        code: u16,
        repeat: bool,
        modifiers: impl FnOnce() -> Modifiers,
        hand: impl FnOnce(KeyRun) -> (bool, Option<KeyRun>),
        forward: impl FnOnce(Option<KeyNote>),
    ) {
        if self.menu_repeat(code, repeat) {
            return;
        }
        self.latest();
        let forward = |note| {
            let mut stopped = self.stopped().get();
            stopped.remove(code);
            self.stopped().set(stopped);
            forward(note);
        };
        if !self.text_on() {
            if !self.stopped().get().drops(code, repeat) {
                forward(None);
            }
            return;
        }
        let fresh = KeyRun::new(code, modifiers());
        let (taken, run) = hand(fresh);
        match run.unwrap_or(fresh).route(taken) {
            Route::Noted(note) => forward(Some(note)),
            Route::Whole => forward(None),
            Route::Stop => self.stop(code, repeat),
        }
    }

    /// The text system used a key-down of `code` ([`KeySet::used`]).
    fn stop(&self, code: u16, repeat: bool) {
        let mut stopped = self.stopped().get();
        stopped.used(code, repeat);
        self.stopped().set(stopped);
    }
}

/// An offer to the menu in progress: it ends as this drops, so on every way
/// out of the menu's call. It holds the view's offered key-down, which
/// [`MenuView::act`] takes for the action it runs, and one step of the
/// thread's offer depth ([`in_offer`]), which nothing takes before the
/// offer ends.
struct Offering<'a>(&'a Cell<Option<KeyDown>>);

impl<'a> Offering<'a> {
    fn start(offered: &'a Cell<Option<KeyDown>>, key: KeyDown) -> Self {
        offered.set(Some(key));
        OFFER_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self(offered)
    }
}

impl Drop for Offering<'_> {
    fn drop(&mut self) {
        OFFER_DEPTH.with(|depth| depth.set(depth.get() - 1));
        self.0.set(None);
    }
}

thread_local! {
    /// The offers of a chord to the menu running on this thread, any
    /// view's ([`Offering`]; [`in_offer`]).
    static OFFER_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Whether a view's offer of a chord to the menu runs on this thread (the
/// main thread): a validation inside one is on a typed chord's path. Unlike
/// the view's offered key-down, which [`MenuView::act`] takes as the action
/// starts, it holds for the action's whole run (a validation the action
/// sets off), and for every view (a key-window change inside the offer).
/// One thread-local read.
fn in_offer() -> bool {
    OFFER_DEPTH.with(|depth| depth.get() > 0)
}

/// A key-down a menu action may come from: whether it repeats, and its OS
/// time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KeyDown {
    /// A held key's repeat.
    repeat: bool,
    /// Its OS time.
    at: KeyTime,
}

/// `event` as a [`KeyDown`].
fn key_down(event: &NSEvent) -> KeyDown {
    KeyDown {
        repeat: event.isARepeat(),
        at: KeyTime::from_secs(event.timestamp()),
    }
}

/// Whether `event` is a key-down with Command held, which the view offers
/// to the menu.
fn chord(event: &NSEvent) -> bool {
    event.r#type() == NSEventType::KeyDown
        && event
            .modifierFlags()
            .contains(NSEventModifierFlags::Command)
}

/// A Command key-down the view declined, stamped for its whole dispatch's
/// debug line ([`TextView::reached`]), in seconds on the key-down's own
/// clock.
#[derive(Clone, Copy, Debug)]
struct Declined {
    /// The key-down.
    key: DeclinedKey,
    /// `performKeyEquivalent:`'s entry (the first, when AppKit called it
    /// more than once for the key-down).
    entry: f64,
    /// The view's return to AppKit (the last).
    left: f64,
    /// The seconds the view spent writing its own debug lines for it, left
    /// out of its part ([`TextView::reached`]).
    logged: f64,
    /// How the view declined it.
    how: How,
    /// The view's `performKeyEquivalent:` calls for it.
    offers: u8,
    /// The main menu's skips so far as the view returned
    /// ([`menu_chords::skipped`]): one more by `keyDown:` means the main
    /// menu skipped its search of this key-down.
    skips: u32,
}

/// A key-down as `performKeyEquivalent:` and `keyDown:` both see it: its
/// key code, whether it repeats, and its OS time's bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DeclinedKey {
    code: u16,
    repeat: bool,
    time: u64,
}

impl DeclinedKey {
    fn of(event: &NSEvent) -> Self {
        Self {
            code: event.keyCode(),
            repeat: event.isARepeat(),
            time: event.timestamp().to_bits(),
        }
    }
}

/// How the view declined a chord ([`Declined`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    /// Passed by with no search ([`menu_chords::gate`]).
    Passed(Pass),
    /// Searched; the menu declined it.
    Searched,
    /// Not offered (not the key window, or inside an offer).
    Unoffered,
}

/// A menu search running, for its debug line ([`search_menu`]): the first
/// of the view's actions it ran, stamped, and the view's validations of
/// its items.
#[derive(Debug, Default)]
struct SearchProbe {
    /// The first of the view's actions the search ran.
    action: Option<ActionStamp>,
    /// How many of its items the view validated during the search.
    validations: u32,
    /// The time those validations took, in seconds.
    validating: f64,
    /// How many check marks those validations set (`setState:`).
    set_states: u32,
    /// The time those `setState:` calls took, in seconds, inside
    /// `validating`.
    setting: f64,
}

/// A validation's stamp for its check mark's `setState:`, and its title's
/// `setTitle:` as the menu opens ([`TextView::retitle`], never inside a
/// stamped search, which offers a chord)
/// ([`TextView::timed_validation`]): the calls made and their time in
/// seconds, while a search is stamped; `None` otherwise (no clock read).
struct SetStates(Cell<Option<(u32, f64)>>);

impl SetStates {
    /// Make the AppKit call `set`, timed when stamped.
    fn set(&self, set: impl FnOnce()) {
        let Some((count, time)) = self.0.get() else {
            set();
            return;
        };
        let at = uptime();
        set();
        self.0.set(Some((count + 1, time + (uptime() - at))));
    }
}

/// One of the view's actions inside a menu search ([`TextView::stamped`]),
/// in seconds since boot on the key-down's own clock
/// (`NSEvent.timestamp`'s).
#[derive(Debug)]
struct ActionStamp {
    /// Its start.
    at: f64,
    /// Its end.
    end: f64,
    /// Its selector.
    selector: &'static str,
    /// What the view decided.
    act: Act,
    /// The title of the item that sent it, when a menu item did.
    item: Option<String>,
}

/// Now, in seconds since boot on the key-down's clock: `systemUptime`
/// reads the clock `NSEvent.timestamp` is on (the event clock's test,
/// `system_uptime_and_media_time_share_one_clock`).
fn uptime() -> f64 {
    NSProcessInfo::processInfo().systemUptime()
}

/// Whole microseconds from `from` to `to`, seconds on one clock; 0 when
/// `to` is earlier.
fn micros(from: f64, to: f64) -> u64 {
    Duration::try_from_secs_f64(to - from).map_or(0, |span| {
        u64::try_from(span.as_micros()).unwrap_or(u64::MAX)
    })
}

/// The modifiers `event` was typed with, for the view's debug lines
/// (`mods`): `cmd`, `ctrl`, `opt` and `shift`, in that order, joined by
/// `+`, or `none`. Two chords on one key read apart: Ctrl-Cmd-Left is
/// `cmd+ctrl`, Cmd-Left `cmd`, though their characters are the same
/// (council c1, review-opus N3). The function and keypad flags AppKit
/// sets on every arrow are left out. A table lookup, no allocation; read
/// only inside a debug line, which a release build compiles out.
fn mods(event: &NSEvent) -> &'static str {
    mods_of(event.modifierFlags())
}

/// [`mods`]' table, indexed by `flags`' Command, Control, Option and Shift
/// bits (index bits 0 to 3). Each entry names its own bits in that order
/// (`each_mods_name_is_built_from_its_bits` checks all 16). Every other
/// flag is left out.
fn mods_of(flags: NSEventModifierFlags) -> &'static str {
    const NAMES: [&str; 16] = [
        "none",
        "cmd",
        "ctrl",
        "cmd+ctrl",
        "opt",
        "cmd+opt",
        "ctrl+opt",
        "cmd+ctrl+opt",
        "shift",
        "cmd+shift",
        "ctrl+shift",
        "cmd+ctrl+shift",
        "opt+shift",
        "cmd+opt+shift",
        "ctrl+opt+shift",
        "cmd+ctrl+opt+shift",
    ];
    let bit = |flag: NSEventModifierFlags, at: u32| usize::from(flags.contains(flag)) << at;
    NAMES[bit(NSEventModifierFlags::Command, 0)
        | bit(NSEventModifierFlags::Control, 1)
        | bit(NSEventModifierFlags::Option, 2)
        | bit(NSEventModifierFlags::Shift, 3)]
}

/// The main menu a chord is searched in ([`search_menu`]), with what the
/// view already read for it.
#[derive(Clone, Copy)]
struct Searched<'a> {
    /// The application, which sends a found item's action.
    app: &'a NSApplication,
    /// The main menu.
    menu: &'a NSMenu,
    /// The gate's answer, with the key-down's chord.
    gated: &'a Gated,
}

/// The main menu's search for `event`'s item: whether it took the key.
/// The view searches only a chord the menu's items could take
/// ([`menu_chords::gate`]); `prime`: the menu is walked after this search
/// (logged as `prime`). The search is the view's own find and fire of the
/// item by the route ([`menu_fire::ROUTE`], [`fire_chord`]), or the menu's
/// own (`performKeyEquivalent:`) when the route finds no item, declines
/// the one it finds, or a dev build's switch picks it; always the menu's
/// own for the prime, while the chord table is open ([`Gated::open`]), and
/// for a chord the current table holds no item on by its key alone
/// ([`Gated::held`]): the find would miss.
///
/// With debug events on, one debug line per search, as the beep's
/// ([`crate::app::host_calls::system_beep`]): the search's time (`micros`),
/// whether it took the key, the chord's characters and modifiers (`mods`,
/// [`mods`]), whether the key-down is a held key's repeat, and in
/// microseconds from the key-down to the search (`key_to_search`), from
/// the search to the first of the view's actions it ran
/// (`search_to_action`), that action's own time
/// (`action_micros`) and from its end to the search's return
/// (`action_to_return`), with the action's selector, what the view decided
/// (`act`) and its item's title. It also counts the view's validations of
/// the menu's items during the search (`validations`) and gives their
/// total time (`validate_micros`): the view's own share of the search
/// beside its action, and of that, the check marks' `setState:` calls
/// (`set_states`, `set_state_micros`). A held app chord's repeat runs the
/// action, which decides `Nothing`, so its line shows AppKit's own time
/// around an action that does no work. The line also names the arm that
/// fired the chord (`fire`, [`menu_fire::fire`]), whether an arm that
/// finds the item found none and fell back to the menu's search
/// (`fell_back`), whether the table held the chord by its key (`held`;
/// false: the menu's own search, with no find), the time such an arm's
/// find took, hit or miss (`find_micros`, inside `search_to_action` when
/// an action ran), and the key-down's own time (`key_at`, microseconds
/// since boot), so a run's lines can be paired press by press (F-563's
/// no-flash arm). A build that compiles debug events out (release) reads
/// no clock and stamps nothing.
fn search_menu(
    menu: Searched<'_>,
    event: &NSEvent,
    probe: &Cell<Option<SearchProbe>>,
    prime: bool,
    logging: &Cell<f64>,
) -> bool {
    #[cfg(feature = "testing")]
    SEARCHES.set(SEARCHES.get().wrapping_add(1));
    // The view's find reads the bar as the last walk saw it: the menu's own
    // search fires the prime (it fills the menus AppKit fills lazily, at
    // the first search, before the walk that follows it) and any chord
    // while the table is open (a menu that fills itself inside a search).
    // With the dev switch's prefilter `off` nothing is walked, so neither
    // applies: the arm in force fires every chord. A chord the current
    // table holds no item on, by its key alone, is one the find would miss
    // (a wild bar searches every character chord): the menu's own search,
    // with no walk before it.
    let fire = if prime || menu.gated.open || !menu.gated.held {
        Fire::Menu
    } else {
        menu_fire::fire()
    };
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return fire_chord(menu, event, fire, false).taken;
    }
    let start = uptime();
    probe.set(Some(SearchProbe::default()));
    let Fired {
        taken,
        found_at,
        fell_back,
    } = fire_chord(menu, event, fire, true);
    let end = uptime();
    let SearchProbe {
        action,
        validations,
        validating,
        set_states,
        setting,
    } = probe.take().unwrap_or_default();
    let chars = event
        .charactersIgnoringModifiers()
        .and_then(|chars| utf8_of(&chars, str::to_owned))
        .unwrap_or_default();
    tracing::debug!(
        micros = micros(start, end),
        taken,
        chars = chars.as_str(),
        mods = mods(event),
        repeat = event.isARepeat(),
        key_to_search = micros(event.timestamp(), start),
        validations,
        validate_micros = micros(0.0, validating),
        set_states,
        set_state_micros = micros(0.0, setting),
        prime,
        fire = fire.name(),
        fell_back,
        held = menu.gated.held,
        find_micros = found_at.map(|at| micros(start, at)),
        key_at = micros(0.0, event.timestamp()),
        search_to_action = action.as_ref().map(|action| micros(start, action.at)),
        action_micros = action.as_ref().map(|action| micros(action.at, action.end)),
        action_to_return = action.as_ref().map(|action| micros(action.end, end)),
        action = action.as_ref().map(|action| action.selector),
        act = action
            .as_ref()
            .map(|action| tracing::field::debug(action.act)),
        item = action.as_ref().and_then(|action| action.item.as_deref()),
        "the menu's key-equivalent search returned"
    );
    logging.set(logging.get() + (uptime() - end));
    taken
}

/// What the view's search fired ([`fire_chord`]).
struct Fired {
    /// The chord was taken.
    taken: bool,
    /// When the view's find returned, hit or miss, in seconds on the
    /// key-down's clock, while stamped; `None` for the menu's own search.
    found_at: Option<f64>,
    /// The view's arm found no item, or declined the one it found, and the
    /// menu's own search ran.
    fell_back: bool,
}

/// Fire `event` through the main menu, by the arm `fire` ([`menu_fire`]):
/// the menu's own search (`performKeyEquivalent:`, with its title
/// highlight), or the item the view finds ([`menu_fire::find`], by the
/// chord the gate read) sent by its menu (with the highlight) or by the
/// application (without it) ([`menu_fire::fire_item`]), falling back to the
/// menu's search when it finds none, or when the item it finds validates
/// off: AppKit's search goes on past such an item to a later one on the
/// same chord, and runs here, inside the view's offer, so a chord it takes
/// is told (`MenuTook`). `stamp`: read the clock as the find returns, hit
/// or miss (debug events on).
fn fire_chord(menu: Searched<'_>, event: &NSEvent, fire: Fire, stamp: bool) -> Fired {
    let Searched { app, menu, gated } = menu;
    let search = |found_at, fell_back| Fired {
        taken: menu.performKeyEquivalent(event),
        found_at,
        fell_back,
    };
    if fire == Fire::Menu {
        return search(None, false);
    }
    let found = menu_fire::find(menu, &gated.chord, gated.opt_out);
    let found_at = stamp.then(uptime);
    let Some(found) = found else {
        return search(found_at, true);
    };
    if !menu_fire::fire_item(app, &found, fire) {
        return search(found_at, true);
    }
    Fired {
        taken: true,
        found_at,
        fell_back: false,
    }
}

/// The view's searches of the menu so far, on this thread, for tests that
/// check a chord was passed by with no search ([`search_menu`]).
#[cfg(feature = "testing")]
#[doc(hidden)]
pub fn menu_searches() -> u32 {
    SEARCHES.get()
}

#[cfg(feature = "testing")]
thread_local! {
    /// [`menu_searches`]' count.
    static SEARCHES: Cell<u32> = const { Cell::new(0) };
}

/// Log, with debug events on, a chord `event` the view passed by with no
/// search for `why` ([`menu_chords::gate`]): the view's time for it from
/// `start` (`performKeyEquivalent:`'s entry; `None` with debug events
/// off), the chord's characters with no modifiers but Shift (`chars`) and
/// as its modifiers type them (`typed`), its modifiers (`mods`, [`mods`])
/// and whether it repeats. `logging` gains the line's own time.
fn passed_by(event: &NSEvent, why: Pass, start: Option<f64>, logging: &Cell<f64>) {
    let Some(start) = start else {
        return;
    };
    let at = uptime();
    let micros = micros(start, at);
    let text = |chars: Option<Retained<NSString>>| {
        chars
            .and_then(|chars| utf8_of(&chars, str::to_owned))
            .unwrap_or_default()
    };
    let chars = text(event.charactersIgnoringModifiers());
    let typed = text(event.characters());
    tracing::debug!(
        micros,
        why = tracing::field::debug(why),
        chars = chars.as_str(),
        typed = typed.as_str(),
        mods = mods(event),
        repeat = event.isARepeat(),
        "the menu prefilter passed a chord by"
    );
    logging.set(logging.get() + (uptime() - at));
}

impl MenuView for TextView {
    fn offered(&self) -> &Cell<Option<KeyDown>> {
        &self.ivars().offered
    }

    fn stopped(&self) -> &Cell<KeySet> {
        &self.ivars().stopped
    }

    fn menu_taken(&self) -> &Cell<KeySet> {
        &self.ivars().menu_taken
    }

    fn ceiling_refused(&self) -> &Cell<bool> {
        &self.ivars().ceiling_refused
    }

    fn handling(&self) -> bool {
        self.ivars().handling.get()
    }

    fn latest(&self) {
        self.sync();
    }

    fn current_key(&self) -> Option<KeyDown> {
        NSApplication::sharedApplication(MainThreadMarker::from(self))
            .currentEvent()
            .filter(|event| event.r#type() == NSEventType::KeyDown)
            .map(|event| key_down(&event))
    }

    fn command(
        &self,
        command: Command,
        text: String,
        seen: u32,
        repeat: bool,
        key: Option<KeyTime>,
    ) {
        if let Some(host) = self.ivars().host.get() {
            host.command(command, text, seen, repeat, key);
        }
    }

    fn read_clipboard(&self) -> Option<String> {
        self.ivars().host.get()?.read_clipboard()
    }

    fn owed_calls(&self) -> u32 {
        self.make_calls()
    }

    fn beep(&self) {
        crate::app::host_calls::system_beep();
    }

    fn menu_took(&self, at: KeyTime) {
        if let Some(host) = self.ivars().host.get() {
            host.menu_took(at);
        }
    }

    fn commands(&self) -> Option<&CommandWords> {
        self.ivars().host.get().map(|host| host.commands())
    }

    fn titles(&self) -> Option<&MenuTitles> {
        self.ivars().host.get().map(|host| host.titles())
    }
}

/// The app's item `sender` is, when it is one of the bar's: a menu item
/// that sends `kuiCommand:` with a tag naming its command and its places
/// ([`ItemTag`]).
fn bar_item(sender: Option<&AnyObject>) -> Option<ItemTag> {
    let item = sender?.downcast_ref::<NSMenuItem>()?;
    if item.action() != Some(sel!(kuiCommand:)) {
        return None;
    }
    ItemTag::from_tag(item.tag())
}

/// Whether `item`'s chord is one a text field types
/// ([`menu_actions::types_in_text`]).
fn item_types_in_text(item: &NSMenuItem) -> bool {
    let key = item.keyEquivalent();
    if key.length() != 1 {
        return false;
    }
    let mask = item.keyEquivalentModifierMask();
    menu_actions::types_in_text(
        key.characterAtIndex(0),
        mask.contains(NSEventModifierFlags::Command),
        mask.contains(NSEventModifierFlags::Option),
        mask.contains(NSEventModifierFlags::Control),
    )
}

/// The substring's attributes at `font_size`: the field's font, made once
/// per size and kept in `cache` (a retain, no allocation, while the size
/// holds).
fn attributes_at(
    cache: &Cell<Option<(u32, Retained<Attributes>)>>,
    font_size: f32,
) -> Retained<Attributes> {
    let bits = font_size.to_bits();
    let kept = cache.take();
    let attributes = match kept {
        Some((size, attributes)) if size == bits => attributes,
        _ => {
            // 0 asks for the system's default size, for a field that
            // gave none.
            let size = if font_size.is_finite() && font_size > 0.0 {
                f64::from(font_size)
            } else {
                0.0
            };
            let font = NSFont::systemFontOfSize(size);
            // SAFETY: AppKit's constant, a static string.
            let key = unsafe { NSFontAttributeName };
            Attributes::from_slices(&[key], &[&**font])
        }
    };
    cache.set(Some((bits, Retained::clone(&attributes))));
    attributes
}

/// A button number's bit, for the first 32 buttons; 0 past them, which
/// the input context never takes.
const fn button_bit(number: isize) -> u32 {
    if 0 <= number && number < 32 {
        1 << number
    } else {
        0
    }
}

/// NSNotFound, as an index.
#[allow(
    clippy::cast_sign_loss,
    reason = "NSNotFound is NSIntegerMax, which an NSUInteger holds"
)]
const fn not_found() -> NSUInteger {
    NSNotFound as NSUInteger
}

/// A UTF-16 range as an NSRange.
fn ns_range(range: Utf16Range) -> NSRange {
    NSRange::new(range.start as NSUInteger, range.len() as NSUInteger)
}

/// Write `covered` to AppKit's out-parameter, when it gave one.
fn set_actual(actual: *mut NSRange, covered: Utf16Range) {
    if !actual.is_null() {
        // SAFETY: AppKit passes null or a valid, aligned pointer to an
        // NSRange for the call's length, which may be uninitialised: it is
        // written, never read or borrowed.
        unsafe { actual.write(ns_range(covered)) };
    }
}

/// A rect in the view's coordinates (the window's, flipped) as an NSRect.
fn ns_rect(rect: Rect) -> NSRect {
    NSRect::new(
        NSPoint::new(f64::from(rect.origin.x), f64::from(rect.origin.y)),
        NSSize::new(f64::from(rect.size.width), f64::from(rect.size.height)),
    )
}

/// The modifiers `event` was raised with.
fn modifiers_of(event: &NSEvent) -> Modifiers {
    let flags = event.modifierFlags();
    Modifiers {
        shift: flags.contains(NSEventModifierFlags::Shift),
        control: flags.contains(NSEventModifierFlags::Control),
        alt: flags.contains(NSEventModifierFlags::Option),
        super_key: flags.contains(NSEventModifierFlags::Command),
    }
}

/// An NSRange as a UTF-16 range, saturated at `u32::MAX` (an NSNotFound
/// location then lies past any text, and the buffer clamps it).
fn utf16_range(range: NSRange) -> Utf16Range {
    let start = u32::try_from(range.location).unwrap_or(u32::MAX);
    // Not `NSRange::end`, which panics past `usize::MAX`: in a callback
    // from AppKit that would abort.
    let end = u32::try_from(range.location.saturating_add(range.length)).unwrap_or(u32::MAX);
    Utf16Range::new(start, end.max(start))
}

/// The text AppKit gave, an NSString or an NSAttributedString, and its
/// length in UTF-16 units, read lossy ([`lossy_of`]): a lone surrogate,
/// which an input method may send, becomes U+FFFD, one unit as it was, so
/// the text's UTF-16 length is AppKit's and the input method's ranges
/// (the marked text's, the selection's, the replacement's) hold in it. Each
/// call is read on its own: a surrogate pair an input method split across
/// two `insertText:` calls commits two U+FFFD, not its character (no state
/// is kept between calls to join the halves). No `UTF8String`, no
/// autorelease pool, and no allocation up to 23 bytes (one past them; more
/// past 64 units).
fn string_of(string: &AnyObject) -> (KeyText, usize) {
    let read = |string: &NSString| lossy_of(string, |text| KeyText::new(text));
    if let Some(attributed) = string.downcast_ref::<NSAttributedString>() {
        read(&attributed.string())
    } else if let Some(string) = string.downcast_ref::<NSString>() {
        read(string)
    } else {
        (KeyText::default(), 0)
    }
}

/// AppKit's placement for `accessory`.
const fn placement(accessory: Accessory) -> NSTextCursorAccessoryPlacement {
    match accessory {
        Accessory::Caret => NSTextCursorAccessoryPlacement::Unspecified,
        Accessory::Left => NSTextCursorAccessoryPlacement::OffscreenLeft,
        Accessory::Top => NSTextCursorAccessoryPlacement::OffscreenTop,
        Accessory::Right => NSTextCursorAccessoryPlacement::OffscreenRight,
        Accessory::Bottom => NSTextCursorAccessoryPlacement::OffscreenBottom,
    }
}

/// The mode the view applies for the snapshot's `mode`: that, or
/// `Disabled` once the view is shut ([`TextView::shut`]).
const fn in_force(mode: ImeMode, shut: bool) -> ImeMode {
    if shut { ImeMode::Disabled } else { mode }
}

/// Whether secure event input is held for `mode` (one in force) in a
/// window that is `key`: for a password field in the key window only.
fn secure_wanted(mode: ImeMode, key: bool) -> bool {
    mode == ImeMode::Password && key
}

/// What the view does first as its mode changes ([`mode_steps`]), in this
/// order; then it holds secure event input ([`secure_wanted`]) and
/// activates the input context ([`activates`]) by the window as it is
/// after these steps' AppKit calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ModeSteps {
    /// The mode was on: discard any marked text, end the overlay's
    /// composition and deactivate the input context.
    leave: bool,
    /// And it stays on, perhaps for the same field: a discarded composition
    /// is sent as an empty one, so the field ends its own ([`tells`]).
    tell: bool,
    /// Limit the input sources to the Roman ones (`Some(true)`), or lift
    /// the limit (`Some(false)`).
    roman: Option<bool>,
}

/// The steps from mode `was` to `mode` (both in force), None when it did
/// not change.
fn mode_steps(was: ImeMode, mode: ImeMode) -> Option<ModeSteps> {
    if was == mode {
        return None;
    }
    let (on, was_on) = (mode != ImeMode::Disabled, was != ImeMode::Disabled);
    let password = mode == ImeMode::Password;
    Some(ModeSteps {
        leave: was_on,
        tell: was_on && on,
        roman: (password != (was == ImeMode::Password)).then_some(password),
    })
}

/// Whether the view tells the field its composition ended as the mode
/// changes by `steps`: the view held marked text (`marked`), the mode
/// stays on, and the snapshot's barrier did not end the composition
/// already (`ended`: then the field ended its own).
const fn tells(steps: ModeSteps, marked: bool, ended: bool) -> bool {
    marked && steps.tell && !ended
}

/// Whether the view activates the input context for `mode` (one in force):
/// it is on, the window is key and the view its first responder.
fn activates(mode: ImeMode, key: bool, first: bool) -> bool {
    mode != ImeMode::Disabled && key && first
}

/// The input sources a password field allows: the Roman ones, as AppKit's
/// secure text field does.
fn roman_locales() -> Retained<NSArray<NSString>> {
    // SAFETY: AppKit's constant, an immutable string set before any code
    // runs, of the type its header gives.
    let roman = unsafe { NSAllRomanInputSourcesLocaleIdentifier };
    NSArray::from_slice(&[roman])
}

/// An empty composition: it ends the one the field holds.
fn cancelled() -> TextInputEvent {
    TextInputEvent::Mark {
        text: KeyText::default(),
        selected: Utf16Range::new(0, 0),
        replace: None,
    }
}

/// `input`'s kind and its text's length in bytes, for a log that must not
/// print what was typed.
fn shape(input: &TextInputEvent) -> (&'static str, usize) {
    match input {
        TextInputEvent::Insert { text, .. } => ("insert", text.len()),
        TextInputEvent::Mark { text, .. } => ("mark", text.len()),
        TextInputEvent::Unmark => ("unmark", 0),
        TextInputEvent::Command(_) => ("command", 0),
    }
}

/// An object's address, to compare responders by identity.
fn address(object: &AnyObject) -> *const AnyObject {
    std::ptr::from_ref(object)
}

/// The address of `window`'s first responder, if any.
fn first_responder(window: &NSWindow) -> Option<*const AnyObject> {
    window
        .firstResponder()
        .as_deref()
        .map(|holder| address(holder.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    use kui_types::{ImeEdit, ImePrediction, ImeSnapshotLocal};

    use EditDirection::{Backward, Forward, Left, Right};
    use EditUnit::{Document, Grapheme, Line, Paragraph, Word};

    const fn moves(dir: EditDirection, unit: EditUnit, extend: bool) -> TextCommand {
        TextCommand::Move { dir, unit, extend }
    }

    const fn deletes(dir: EditDirection, unit: EditUnit) -> TextCommand {
        TextCommand::Delete { dir, unit }
    }

    /// Every action the table maps, in both forms where AppKit has both.
    #[test]
    fn each_mapped_selector_gives_its_command() {
        let pairs: [(&str, EditDirection, EditUnit); 14] = [
            ("moveLeft", Left, Grapheme),
            ("moveRight", Right, Grapheme),
            ("moveBackward", Backward, Grapheme),
            ("moveForward", Forward, Grapheme),
            ("moveWordLeft", Left, Word),
            ("moveWordRight", Right, Word),
            ("moveWordBackward", Backward, Word),
            ("moveWordForward", Forward, Word),
            ("moveToLeftEndOfLine", Left, Line),
            ("moveToRightEndOfLine", Right, Line),
            ("moveToBeginningOfLine", Backward, Line),
            ("moveToEndOfLine", Forward, Line),
            ("moveToBeginningOfParagraph", Backward, Paragraph),
            ("moveToEndOfParagraph", Forward, Paragraph),
        ];
        let documents = [
            ("moveToBeginningOfDocument", Backward, Document),
            ("moveToEndOfDocument", Forward, Document),
        ];
        for (action, dir, unit) in pairs.into_iter().chain(documents) {
            let plain = format!("{action}:");
            let extended = format!("{action}AndModifySelection:");
            assert_eq!(
                selector_command(plain.as_bytes()),
                Some(moves(dir, unit, false)),
                "{plain}"
            );
            assert_eq!(
                selector_command(extended.as_bytes()),
                Some(moves(dir, unit, true)),
                "{extended}"
            );
        }
        let extended_only = [
            ("moveParagraphBackwardAndModifySelection:", Backward),
            ("moveParagraphForwardAndModifySelection:", Forward),
        ];
        for (selector, dir) in extended_only {
            assert_eq!(
                selector_command(selector.as_bytes()),
                Some(moves(dir, Paragraph, true))
            );
        }
        assert_eq!(
            selector_command(b"scrollToBeginningOfDocument:"),
            Some(moves(Backward, Document, false)),
            "Home"
        );
        assert_eq!(
            selector_command(b"scrollToEndOfDocument:"),
            Some(moves(Forward, Document, false)),
            "End"
        );
        let removals = [
            ("deleteBackward:", Backward, Grapheme),
            ("deleteForward:", Forward, Grapheme),
            ("deleteWordBackward:", Backward, Word),
            ("deleteWordForward:", Forward, Word),
            ("deleteToBeginningOfLine:", Backward, Line),
            ("deleteToEndOfLine:", Forward, Line),
            ("deleteToBeginningOfParagraph:", Backward, Paragraph),
            ("deleteToEndOfParagraph:", Forward, Paragraph),
        ];
        for (selector, dir, unit) in removals {
            assert_eq!(
                selector_command(selector.as_bytes()),
                Some(deletes(dir, unit)),
                "{selector}"
            );
        }
        assert_eq!(
            selector_command(b"selectAll:"),
            Some(TextCommand::SelectAll)
        );
    }

    /// The actions a widget reads as keys, and forms AppKit does not send,
    /// map to nothing.
    #[test]
    fn other_selectors_map_to_nothing() {
        for selector in [
            "insertNewline:",
            "insertTab:",
            "insertBacktab:",
            "cancelOperation:",
            "moveUp:",
            "moveDown:",
            "moveUpAndModifySelection:",
            "pageUp:",
            "scrollPageDown:",
            "noop:",
            "complete:",
            "transpose:",
            "yank:",
            "capitalizeWord:",
            "deleteBackwardByDecomposingPreviousCharacter:",
            "deleteBackwardAndModifySelection:",
            "selectAllAndModifySelection:",
            "scrollToBeginningOfDocumentAndModifySelection:",
            "moveParagraphBackward:",
            "moveLeft",
            "",
        ] {
            assert_eq!(selector_command(selector.as_bytes()), None, "{selector:?}");
        }
    }

    /// A key that raised a selector goes on noted, mapped or not and with
    /// text or not; one the context left alone goes whole; any other
    /// stops.
    #[test]
    fn a_key_goes_where_its_callbacks_say() {
        let run = KeyRun::new(36, Modifiers::default());
        assert_eq!(run.route(false), Route::Whole, "nothing happened");
        assert_eq!(run.route(true), Route::Stop, "taken with no callback");
        let mut typed = run;
        typed.text();
        assert_eq!(typed.route(true), Route::Stop, "typed text");
        assert_eq!(typed.route(false), Route::Stop, "text, though not taken");
        let mut unmapped = run;
        assert!(unmapped.selector(None));
        assert_eq!(
            unmapped.route(true),
            Route::Noted(KeyNote::new(36)),
            "insertNewline:"
        );
        let mut mixed = typed;
        let select_all = Some(TextCommand::SelectAll);
        assert!(mixed.selector(select_all));
        let mut note = KeyNote::new(36);
        assert!(note.push(TextCommand::SelectAll));
        assert_eq!(
            mixed.route(true),
            Route::Noted(note),
            "a commit then a command"
        );
    }

    /// A key's mapped commands stay in order, past an unmapped one, and a
    /// fourth is refused.
    #[test]
    fn a_key_keeps_three_mapped_commands() {
        let mut run = KeyRun::new(0, Modifiers::default());
        let commands = [
            Some(moves(Left, Word, false)),
            None,
            Some(deletes(Backward, Line)),
            Some(moves(Right, Line, true)),
        ];
        for command in commands {
            assert!(run.selector(command));
        }
        assert!(!run.selector(Some(TextCommand::SelectAll)), "a fourth");
        let Route::Noted(note) = run.route(true) else {
            panic!("noted");
        };
        assert_eq!(
            note.commands,
            [
                Some(moves(Left, Word, false)),
                Some(deletes(Backward, Line)),
                Some(moves(Right, Line, true))
            ]
        );
    }

    /// The stopped keys: a code is held until removed, and codes past 127
    /// are never held.
    #[test]
    fn a_stopped_key_is_held_until_its_release() {
        let mut set = KeySet::default();
        set.insert(0);
        set.insert(63);
        set.insert(64);
        set.insert(127);
        set.insert(128);
        assert!(set.contains(63) && set.contains(64), "both words");
        let mut high = KeySet::default();
        high.insert(64);
        assert!(
            !high.contains(0),
            "a key in one word leaves the other alone"
        );
        assert!(set.remove(63) && set.remove(64));
        assert!(!set.contains(63) && !set.contains(64));
        assert!(set.remove(127));
        assert!(!set.remove(127), "removed once");
        assert!(!set.remove(128), "past the codes");
        assert!(set.remove(0));
        assert_eq!(set, KeySet::default());
    }

    /// The view's class registers with no window: objc2 checks its ivars'
    /// layout there, and an ivar aligned past 8 bytes panics at a window's
    /// first install.
    #[test]
    fn the_view_class_registers_with_its_ivars() {
        use objc2_06::ClassType;
        let class = TextView::class();
        assert_eq!(class.name().to_str(), Ok("KuiTextView"));
        assert!(class.instance_size() >= size_of::<TextViewIvars>());
    }

    /// A press stays with the side that took its first key-down: one the
    /// text system used keeps its repeats and its release from winit, and
    /// one winit reported keeps its release though the text system used a
    /// repeat.
    #[test]
    fn a_press_stays_with_the_side_that_took_it() {
        let mut set = KeySet::default();
        set.used(4, false);
        assert!(set.contains(4), "the text system's press");
        assert!(set.drops(4, true), "its repeat, with the text system off");
        assert!(!set.drops(4, false), "a new press goes to winit");
        set.used(5, true);
        assert!(!set.contains(5), "winit's press keeps its release");
        assert!(!set.drops(5, true));
        set.used(200, false);
        assert!(!set.contains(200), "past the codes");
    }

    /// AppKit's strings as text with their UTF-16 lengths: a string with
    /// no UTF-8 form (a lone surrogate, F-754), plain or attributed, reads
    /// lossy, U+FFFD in the surrogate's place, one unit as it was, so the
    /// text's UTF-16 length is AppKit's (checked first, before anything
    /// else can fail); a plain and an attributed string, short (inline,
    /// with no allocation of its own) and long; anything else as no text.
    #[test]
    fn appkit_strings_become_text() {
        use objc2_foundation_03::NSObject;
        let unpaired = of_units(&[0x61, 0xD800]);
        let lossy = (KeyText::new("a\u{FFFD}"), 2);
        assert_eq!(
            string_of(unpaired.as_ref()),
            lossy,
            "a lone surrogate as U+FFFD"
        );
        let attributed = NSAttributedString::from_nsstring(&unpaired);
        assert_eq!(
            string_of(attributed.as_ref()),
            lossy,
            "a lone surrogate as U+FFFD"
        );
        let short = NSString::from_str("añb");
        let long = NSString::from_str("a composition longer than 23 bytes, é");
        let attributed = NSAttributedString::from_nsstring(&long);
        // The units are copied by CoreFoundation's C call, which objc2 does
        // not check against a method's types (F-767): no allocation in a
        // debug build either.
        let before = crate::alloc_counter::thread_snapshot();
        let (text, len) = string_of(short.as_ref());
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert_eq!((text.as_str(), len), ("añb", 3));
        assert!(delta.is_zero(), "a short text allocated: {delta:?}");
        assert!(!text.is_heap_allocated());
        let (text, len) = string_of(attributed.as_ref());
        assert_eq!(text.as_str(), "a composition longer than 23 bytes, é");
        assert_eq!(len, 37);
        let other = NSObject::new();
        assert_eq!(string_of(other.as_ref()), (KeyText::default(), 0));
    }

    /// A key whose strings winit cannot read (either has no UTF-8 form)
    /// goes to it as a copy with them read lossy, each lone surrogate as
    /// U+FFFD, its other fields kept; a key whose strings read, empty ones
    /// (a dead key's) among them, goes as itself (F-769).
    #[test]
    fn a_key_winit_cannot_read_goes_to_it_lossy() {
        use crate::ns_string::testing::key_with;
        let fields = |event: &NSEvent| {
            (
                event.r#type(),
                event.keyCode(),
                event.modifierFlags(),
                event.isARepeat(),
                event.timestamp().to_bits(),
                event.windowNumber(),
                event.locationInWindow(),
            )
        };
        let (a, empty) = (NSString::from_str("a"), NSString::new());
        for (case, (typed, ignoring)) in [(&a, &a), (&empty, &empty), (&a, &empty)]
            .into_iter()
            .enumerate()
        {
            let key = key_with(typed, ignoring);
            assert!(
                matches!(readable_key(&key), Readable::Itself),
                "case {case}"
            );
        }
        let (lone, split) = (of_units(&[0xD800]), of_units(&[0x61, 0xDC00, 0x62]));
        for (typed, ignoring, read) in [
            (&lone, &lone, ["\u{FFFD}", "\u{FFFD}"]),
            (&a, &lone, ["a", "\u{FFFD}"]),
            (&split, &a, ["a\u{FFFD}b", "a"]),
        ] {
            let key = key_with(typed, ignoring);
            let Readable::Copy(copy) = readable_key(&key) else {
                panic!("{read:?}: a copy");
            };
            let strings = [copy.characters(), copy.charactersIgnoringModifiers()]
                .map(|string| utf8_of(&string.expect("a key's strings"), str::to_owned));
            assert_eq!(strings, read.map(|text| Some(text.to_owned())));
            assert_eq!(fields(&copy), fields(&key), "{read:?}");
        }
    }

    /// A key whose strings read goes to winit as itself with no allocation
    /// of kui-host's (F-769): the check is message sends. A debug build's
    /// objc2 allocates in its type check, so the count runs in release
    /// builds.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "objc2's debug type check allocates")]
    fn a_readable_key_goes_to_winit_with_no_allocation() {
        let key = crate::ns_string::testing::key_down(&NSString::from_str("a"));
        let before = crate::alloc_counter::thread_snapshot();
        drop(std::hint::black_box(Box::new(0_u64)));
        let planted = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert_eq!(planted.allocs, 1, "the counter counts");
        let before = crate::alloc_counter::thread_snapshot();
        for _ in 0..64 {
            assert!(matches!(
                std::hint::black_box(readable_key(&key)),
                Readable::Itself
            ));
        }
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert!(delta.is_zero(), "{delta:?}");
    }

    /// The pass line reads a key-down's strings checked (F-754): one whose
    /// strings have no UTF-8 form (each a lone surrogate) logs both empty.
    /// The unchecked conversion sliced their NULL `UTF8String`: an abort.
    /// The gate never passes such a key-down by (a lone surrogate is a
    /// foreign unit: searched), so the line is written directly; the
    /// search and dispatch lines are fed one through the view in kui-host's
    /// `tests/menu_view.rs`.
    #[test]
    #[cfg_attr(not(debug_assertions), ignore = "debug events compiled out")]
    fn the_pass_line_logs_strings_with_no_utf8_form_empty() {
        use crate::ns_string::testing::{assert_lone, empty, key_down, logged};

        let event = key_down(&of_units(&[0xD800]));
        assert_lone(event.characters().as_deref(), "the key-down's characters");
        assert_lone(
            event.charactersIgnoringModifiers().as_deref(),
            "its characters with no modifiers",
        );
        let logging = Cell::new(0.0);
        let lines = logged(tracing::Level::DEBUG, || {
            passed_by(&event, Pass::Unheld, Some(uptime()), &logging);
        });
        assert_eq!(lines.len(), 1, "one pass line: {lines:?}");
        assert!(
            empty(&lines[0], "chars") && empty(&lines[0], "typed"),
            "{lines:?}"
        );
    }

    /// A substring whose range cuts a surrogate pair keeps the half it
    /// holds: the string has the slice's units, one for one, and no
    /// U+FFFD in place of the half. The empty cuts include one whose
    /// pointer dangles (`&[]`), the case the helper's SAFETY note names.
    #[test]
    fn a_substring_cut_through_a_surrogate_pair_keeps_its_units() {
        let units: Vec<u16> = "a\u{1F600}b".encode_utf16().collect();
        assert_eq!(units.len(), 4, "one pair");
        for cut in [&units[..2], &units[2..], &units[1..3], &units[..0], &[]] {
            let string = of_units(cut);
            let read: Vec<u16> = (0..string.length())
                .map(|i| string.characterAtIndex(i))
                .collect();
            assert_eq!(read, cut);
        }
    }

    /// AppKit's ranges as UTF-16 ranges: NSNotFound saturates, a range
    /// past `usize::MAX` saturates rather than panics, and an end is never
    /// before its start.
    #[test]
    fn appkit_ranges_become_utf16_ranges() {
        assert_eq!(utf16_range(NSRange::new(1, 2)), Utf16Range::new(1, 3));
        assert_eq!(
            utf16_range(NSRange::new(not_found(), 0)),
            Utf16Range::new(u32::MAX, u32::MAX)
        );
        for overflowing in [
            NSRange::new(usize::MAX, 1),
            NSRange::new(not_found(), usize::MAX),
        ] {
            assert_eq!(
                utf16_range(overflowing),
                Utf16Range::new(u32::MAX, u32::MAX),
                "{overflowing:?} saturates"
            );
        }
        assert_eq!(button_bit(0), 1);
        assert_eq!(button_bit(31), 1 << 31);
        assert_eq!(button_bit(32), 0);
        assert_eq!(button_bit(-1), 0);
    }

    /// The substring's attributes are made once per font size: the same
    /// size gets the same dictionary back, a new size a new one.
    #[test]
    fn the_attributes_are_kept_per_font_size() {
        let cache = Cell::new(None);
        let same = |a: &Retained<Attributes>, b: &Retained<Attributes>| {
            std::ptr::eq(Retained::as_ptr(a), Retained::as_ptr(b))
        };
        let first = attributes_at(&cache, 13.0);
        let again = attributes_at(&cache, 13.0);
        assert!(same(&first, &again), "kept");
        let larger = attributes_at(&cache, 20.0);
        assert!(!same(&first, &larger), "a new size");
        assert_eq!(larger.count(), 1, "the font");
        assert!(same(&larger, &attributes_at(&cache, 20.0)));
    }

    /// Each accessory place is AppKit's: the caret's is the system's own
    /// choice, an edge its off-screen arrow.
    #[test]
    fn each_accessory_place_maps_to_appkits() {
        use NSTextCursorAccessoryPlacement as P;
        assert_eq!(placement(Accessory::Caret), P::Unspecified);
        assert_eq!(placement(Accessory::Left), P::OffscreenLeft);
        assert_eq!(placement(Accessory::Top), P::OffscreenTop);
        assert_eq!(placement(Accessory::Right), P::OffscreenRight);
        assert_eq!(placement(Accessory::Bottom), P::OffscreenBottom);
    }

    /// Each change of mode takes its own steps; no change takes none.
    #[test]
    fn each_mode_change_takes_its_steps() {
        use ImeMode::{Disabled, Password, Text};
        // (was, mode, leave, tell, roman)
        let changes = [
            (Disabled, Text, false, false, None),
            (Disabled, Password, false, false, Some(true)),
            (Text, Disabled, true, false, None),
            (Text, Password, true, true, Some(true)),
            (Password, Disabled, true, false, Some(false)),
            (Password, Text, true, true, Some(false)),
        ];
        for (was, mode, leave, tell, roman) in changes {
            assert_eq!(
                mode_steps(was, mode),
                Some(ModeSteps { leave, tell, roman }),
                "{was:?} to {mode:?}"
            );
        }
        for mode in [Disabled, Text, Password] {
            assert_eq!(mode_steps(mode, mode), None);
        }
    }

    /// The field is told its composition ended only when the view held
    /// marked text, the mode stays on and the snapshot's barrier did not
    /// end the composition already; the input context is activated only
    /// for a mode that is on, in the key window, with the view its first
    /// responder.
    #[test]
    fn the_field_is_told_and_the_context_activated_only_when_due() {
        use ImeMode::{Disabled, Password, Text};
        let stays_on = mode_steps(Text, Password).unwrap();
        let turns_off = mode_steps(Password, Disabled).unwrap();
        // (steps, marked, ended, told)
        let tellings = [
            (stays_on, true, false, true),
            (stays_on, true, true, false),
            (stays_on, false, false, false),
            (turns_off, true, false, false),
        ];
        for (steps, marked, ended, told) in tellings {
            assert_eq!(
                tells(steps, marked, ended),
                told,
                "{steps:?}, marked {marked}, ended {ended}"
            );
        }
        for mode in [Disabled, Text, Password] {
            for (key, first) in [(true, true), (true, false), (false, true), (false, false)] {
                let due = matches!((mode, key, first), (Text | Password, true, true));
                assert_eq!(
                    activates(mode, key, first),
                    due,
                    "{mode:?}, key {key}, first {first}"
                );
            }
        }
    }

    thread_local! {
        static SECURE: std::cell::RefCell<Vec<bool>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn record_secure(on: bool) -> bool {
        SECURE.with_borrow_mut(|calls| calls.push(on));
        true
    }

    /// An AppKit call the fake view took.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Call {
        Discard,
        Tell,
        Deactivate,
        Roman(bool),
        Activate,
        Invalidate,
        /// A menu command sent down the channel, and the key-down time
        /// that stamps it; a Paste's text goes to `FakeView::pasted`.
        Command(Command, Option<KeyTime>),
        /// The pasteboard read, for a Paste.
        Read,
        /// The window's owed host calls made (a Cut's or a Copy's write).
        Calls,
        /// The system beep.
        Beep,
        /// A press the menu took, told down the channel with its key-down's
        /// time.
        Took(KeyTime),
    }

    /// What a run-loop turn inside the fake's next AppKit call does.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Turn {
        /// The window is made key (`true`) or resigns key, and the view's
        /// `focus_changed` holds secure input by it.
        Key(bool),
        /// The view is shut: `shut` sets its flag and gives secure input
        /// back; its sync applies the shut at once outside a take
        /// (`synced`), and takes nothing inside one.
        Shut { synced: bool },
        /// A sync outside a take applies a snapshot of this mode.
        Snapshot(ImeMode),
    }

    /// A view for the mode change's shipped bodies ([`ModeView`]): its
    /// state, whether it has an input context, the window's key status,
    /// secure input through a real guard, whether the input context is
    /// active, a log of the calls, each with the mode in force as it was
    /// made, and the activations made when they were not due.
    struct FakeView {
        mode: Cell<ImeMode>,
        marked: Cell<usize>,
        overlay: RefCell<ImeOverlay>,
        shut: Cell<bool>,
        key: Cell<bool>,
        first: Cell<bool>,
        context: Cell<bool>,
        secure: SecureInput,
        active: Cell<bool>,
        calls: RefCell<Vec<(Call, ImeMode)>>,
        /// The mode in force, key status and first responder of each
        /// activation [`activates`] refused as it was called.
        undue: RefCell<Vec<(ImeMode, bool, bool)>>,
        told: RefCell<Vec<(TextInputEvent, TextFrom)>>,
        /// Runs once, inside the AppKit call after this many more.
        turn: Cell<Option<(u8, Turn)>>,
        // The menu's side ([`MenuView`]).
        offered: Cell<Option<KeyDown>>,
        stopped: Cell<KeySet>,
        menu_taken: Cell<KeySet>,
        ceiling_refused: Cell<bool>,
        /// The input context has an event.
        handling: Cell<bool>,
        /// What the slot holds: the next `latest` takes it, outside the
        /// input context's event.
        pending: Cell<Option<ImeSnapshot>>,
        /// The key-down AppKit is dispatching.
        current: Cell<Option<KeyDown>>,
        /// The text the pasteboard holds, if any.
        pasteboard: RefCell<Option<String>>,
        /// The text each Paste sent carried, in order.
        pasted: RefCell<Vec<String>>,
        /// The host's number of the last clipboard write taken
        /// (`HostCallCell::clipboard_taken`): the owed calls move it on by
        /// one, and so does the read, so a mark sampled anywhere but
        /// between the two shows.
        taken: Cell<u32>,
        /// Each command sent, with its mark and its repeat flag, in order.
        sent: RefCell<Vec<(Command, u32, bool)>>,
        /// The window's menu words.
        words: CommandWords,
        /// The window's run-time menu titles.
        titles: MenuTitles,
    }

    impl FakeView {
        /// Put `text` on the pasteboard, or empty it.
        fn hold(&self, text: Option<&str>) {
            *self.pasteboard.borrow_mut() = text.map(str::to_owned);
        }

        /// In a window that is `key`, the view its first responder, the
        /// mode `Disabled`; secure input makes `secure`'s calls.
        fn new(key: bool, secure: fn(bool) -> bool) -> Self {
            Self {
                mode: Cell::new(ImeMode::Disabled),
                marked: Cell::new(0),
                overlay: RefCell::new(ImeOverlay::new()),
                shut: Cell::new(false),
                key: Cell::new(key),
                first: Cell::new(true),
                context: Cell::new(true),
                secure: SecureInput::with_calls(secure),
                active: Cell::new(false),
                calls: RefCell::new(Vec::new()),
                undue: RefCell::new(Vec::new()),
                told: RefCell::new(Vec::new()),
                turn: Cell::new(None),
                offered: Cell::new(None),
                stopped: Cell::new(KeySet::default()),
                menu_taken: Cell::new(KeySet::default()),
                ceiling_refused: Cell::new(false),
                handling: Cell::new(false),
                pending: Cell::new(None),
                current: Cell::new(None),
                pasteboard: RefCell::new(Some("pasted".to_owned())),
                pasted: RefCell::new(Vec::new()),
                taken: Cell::new(0),
                sent: RefCell::new(Vec::new()),
                words: CommandWords::new(),
                titles: MenuTitles::new(),
            }
        }

        fn in_force(&self) -> ImeMode {
            in_force(self.mode.get(), self.shut.get())
        }

        /// An AppKit call: logged, then the turn inside it, if one is due.
        fn call(&self, call: Call) {
            self.calls.borrow_mut().push((call, self.in_force()));
            match self.turn.get() {
                Some((0, turn)) => {
                    self.turn.set(None);
                    match turn {
                        Turn::Key(on) => self.focus_changed(on),
                        Turn::Shut { synced } => self.shut_now(synced),
                        Turn::Snapshot(mode) => self.take_snapshot(&snapshot(mode, 0)),
                    }
                }
                Some((later, turn)) => self.turn.set(Some((later - 1, turn))),
                None => {}
            }
        }

        /// `TextView::focus_changed`'s hold.
        fn focus_changed(&self, focused: bool) {
            self.key.set(focused);
            self.secure.hold(secure_wanted(self.in_force(), focused));
        }

        /// `TextView::shut`: `synced` when its sync is not inside a take.
        fn shut_now(&self, synced: bool) {
            self.shut.set(true);
            self.secure.hold(false);
            if synced {
                self.apply_mode(ImeMode::Disabled, false);
            }
        }

        /// The calls since the last look, emptied.
        fn take_calls(&self) -> Vec<(Call, ImeMode)> {
            std::mem::take(&mut *self.calls.borrow_mut())
        }
    }

    impl ModeView for FakeView {
        fn mode(&self) -> &Cell<ImeMode> {
            &self.mode
        }

        fn marked(&self) -> &Cell<usize> {
            &self.marked
        }

        fn overlay(&self) -> &RefCell<ImeOverlay> {
            &self.overlay
        }

        fn is_shut(&self) -> bool {
            self.shut.get()
        }

        fn has_context(&self) -> bool {
            self.context.get()
        }

        fn key_and_first(&self) -> (bool, bool) {
            (self.key.get(), self.first.get())
        }

        fn hold(&self, on: bool) {
            self.secure.hold(on);
        }

        fn tell(&self, input: TextInputEvent, from: TextFrom) {
            // A channel send: no turn runs inside it.
            self.calls.borrow_mut().push((Call::Tell, self.in_force()));
            self.told.borrow_mut().push((input, from));
        }

        fn discard_marked(&self) {
            self.call(Call::Discard);
        }

        fn deactivate(&self) {
            self.call(Call::Deactivate);
            self.active.set(false);
        }

        fn set_roman(&self, roman: bool) {
            self.call(Call::Roman(roman));
        }

        fn activate(&self) {
            let (mode, key, first) = (self.in_force(), self.key.get(), self.first.get());
            if !activates(mode, key, first) {
                self.undue.borrow_mut().push((mode, key, first));
            }
            // The context is active once the call returns, whatever ran
            // inside it.
            self.call(Call::Activate);
            self.active.set(true);
        }

        fn invalidate_rects(&self) {
            self.call(Call::Invalidate);
        }
    }

    impl MenuView for FakeView {
        fn offered(&self) -> &Cell<Option<KeyDown>> {
            &self.offered
        }

        fn stopped(&self) -> &Cell<KeySet> {
            &self.stopped
        }

        fn menu_taken(&self) -> &Cell<KeySet> {
            &self.menu_taken
        }

        fn ceiling_refused(&self) -> &Cell<bool> {
            &self.ceiling_refused
        }

        fn handling(&self) -> bool {
            self.handling.get()
        }

        /// `TextView::sync`'s: nothing while the input context has an
        /// event; else the slot's snapshot, then a shut.
        fn latest(&self) {
            if self.handling.get() {
                return;
            }
            if let Some(snapshot) = self.pending.take() {
                self.take_snapshot(&snapshot);
            }
            if self.shut.get() {
                self.apply_mode(ImeMode::Disabled, false);
            }
        }

        fn current_key(&self) -> Option<KeyDown> {
            self.current.get()
        }

        fn command(
            &self,
            command: Command,
            text: String,
            seen: u32,
            repeat: bool,
            key: Option<KeyTime>,
        ) {
            // A channel send: no turn runs inside it.
            self.calls
                .borrow_mut()
                .push((Call::Command(command, key), self.in_force()));
            self.sent.borrow_mut().push((command, seen, repeat));
            if command == Command::Paste {
                self.pasted.borrow_mut().push(text);
            } else {
                assert!(text.is_empty(), "{command:?} carries no text");
            }
        }

        fn read_clipboard(&self) -> Option<String> {
            // The pasteboard server: no turn runs inside it.
            self.calls.borrow_mut().push((Call::Read, self.in_force()));
            self.taken.set(self.taken.get() + 1);
            self.pasteboard.borrow().clone()
        }

        fn owed_calls(&self) -> u32 {
            // The host's calls on the window: no turn runs inside them.
            self.calls.borrow_mut().push((Call::Calls, self.in_force()));
            self.taken.set(self.taken.get() + 1);
            self.taken.get()
        }

        fn beep(&self) {
            self.calls.borrow_mut().push((Call::Beep, self.in_force()));
        }

        fn menu_took(&self, at: KeyTime) {
            // A channel send: no turn runs inside it.
            self.calls
                .borrow_mut()
                .push((Call::Took(at), self.in_force()));
        }

        fn commands(&self) -> Option<&CommandWords> {
            Some(&self.words)
        }

        fn titles(&self) -> Option<&MenuTitles> {
            Some(&self.titles)
        }
    }

    /// A snapshot for field 1 in `mode` (no text focus for `Disabled`),
    /// with this barrier.
    fn snapshot(mode: ImeMode, barrier: u64) -> ImeSnapshot {
        let text = (mode != ImeMode::Disabled).then(|| {
            let mut local = ImeSnapshotLocal::empty(Rect::ZERO);
            local.secure = mode == ImeMode::Password;
            local.hide()
        });
        ImeSnapshot {
            owner: u64::from(text.is_some()),
            text,
            seq: barrier,
            barrier,
            foreign: 0,
            geometry_ok: true,
        }
    }

    /// The view held marked text that it sent as input 1.
    fn composing(view: &FakeView) {
        view.marked.set(1);
        let mark = TextInputEvent::Mark {
            text: KeyText::new("a"),
            selected: Utf16Range::empty(1),
            replace: None,
        };
        view.overlay.borrow_mut().sent(TextEntry::fresh(1), &mark);
    }

    /// A snapshot's mode is in force before any AppKit call its take
    /// makes, so AppKit's queries meanwhile answer by it: a mode change
    /// makes its own calls only, in their order; with the mode unchanged,
    /// the take discards a composition the barrier ended and invalidates
    /// the rects. The mode change's tell continues the composition it ends.
    #[test]
    fn a_snapshots_mode_is_in_force_before_its_takes_appkit_calls() {
        use Call::{Activate, Deactivate, Discard, Invalidate, Roman, Tell};
        use ImeMode::{Password, Text};
        let granted = |_| true;
        // Text to Password with marked text the barrier did not end.
        let view = FakeView::new(true, granted);
        view.take_snapshot(&snapshot(Text, 0));
        assert_eq!(view.take_calls(), [(Activate, Text)]);
        composing(&view);
        view.take_snapshot(&snapshot(Password, 0));
        let expected = [Discard, Tell, Deactivate, Roman(true), Activate];
        assert_eq!(view.take_calls(), expected.map(|made| (made, Password)));
        let told = (
            cancelled(),
            TextFrom {
                key: None,
                at: None,
                continues: true,
            },
        );
        assert_eq!(*view.told.borrow(), [told]);
        assert_eq!(view.marked.get(), 0);
        // The same change when the barrier ended the composition: the
        // field ended its own, so it is not told.
        let view = FakeView::new(true, granted);
        view.take_snapshot(&snapshot(Text, 0));
        view.take_calls();
        composing(&view);
        view.take_snapshot(&snapshot(Password, 1));
        let expected = [Discard, Deactivate, Roman(true), Activate];
        assert_eq!(view.take_calls(), expected.map(|made| (made, Password)));
        assert!(view.told.borrow().is_empty());
        // The mode unchanged: the ended composition, then the rects.
        let view = FakeView::new(true, granted);
        view.take_snapshot(&snapshot(Text, 0));
        view.take_calls();
        composing(&view);
        view.take_snapshot(&snapshot(Text, 1));
        assert_eq!(view.take_calls(), [(Discard, Text), (Invalidate, Text)]);
        assert_eq!(view.marked.get(), 0);
    }

    /// The mode change's tell, an empty mark, continues the composition it
    /// ends. Here the field turned secure mid-composition, and the focus
    /// moved to another field, its text all selected, before the tell
    /// reached the UI thread: the move raised the barrier past the
    /// composition (kui-core's `follow_owner`), so the tell is dead there
    /// (`TextEntry::ended_by`, kui-core's fate rule). A tell that started a
    /// composition of its own would reach the new field and replace its
    /// selection with nothing. The tell is the shipped one; the numbering
    /// and the delivery are restated here from kui-app's runner and
    /// kui-core's dispatch, whose own tests are
    /// `text_numbers_follow_the_views_composition` (kui-app) and
    /// `a_composition_the_focus_left_is_kept_and_its_rest_dropped`
    /// (kui-core); the fate and the edit are kui-types' shared code.
    #[test]
    fn a_mode_changes_tell_never_reaches_the_field_the_focus_moved_to() {
        let view = FakeView::new(true, |_| true);
        view.take_snapshot(&snapshot(ImeMode::Text, 0));
        composing(&view);
        view.take_snapshot(&snapshot(ImeMode::Password, 0));
        let told = view.told.borrow();
        let [(input, from)] = told.as_slice() else {
            panic!("one tell: {told:?}");
        };
        // Numbered as kui-app's runner numbers it (`TextNumbers::next`): an
        // input that continues names the composition's first, input 1.
        let entry = if from.continues {
            TextEntry::continues(2, 1)
        } else {
            TextEntry::fresh(2)
        };
        // The UI thread took input 1, then the focus moved on: the other
        // field's length once `entry` is delivered there.
        let barrier = 1;
        let delivered = |entry: TextEntry| {
            let mut other = ImePrediction {
                len: 3,
                selected: Utf16Range::new(0, 3),
                marked: None,
                revision: 0,
            };
            if !entry.ended_by(barrier) {
                let TextInputEvent::Mark {
                    text,
                    selected,
                    replace,
                } = input
                else {
                    panic!("the tell is a mark: {input:?}");
                };
                other.apply(ImeEdit::Mark {
                    units: u32::try_from(text.encode_utf16().count()).unwrap(),
                    selected: *selected,
                    replace: replace.map(|replace| replace.range),
                });
            }
            other.len
        };
        assert_eq!(
            delivered(entry),
            3,
            "the tell reached the other field: {from:?}"
        );
        // The same mark as a composition of its own would replace the
        // selection.
        assert_eq!(delivered(TextEntry::fresh(2)), 0);
    }

    /// An activation outside a take (`reclaim`'s, after first responder
    /// is taken) whose run-loop turn turns the text system off (a snapshot,
    /// a shut applied at once, or a shut that waits for the input
    /// context's event) or resigns the window's key status leaves the
    /// input context inactive; with nothing in the turn, or a snapshot that
    /// keeps the text system on, it is active.
    #[test]
    fn an_activation_that_turns_the_text_system_off_is_undone() {
        // (turn, active after, text on after)
        let cases = [
            (None, true, true),
            (Some(Turn::Snapshot(ImeMode::Password)), true, true),
            (Some(Turn::Snapshot(ImeMode::Disabled)), false, false),
            (Some(Turn::Shut { synced: true }), false, false),
            (Some(Turn::Shut { synced: false }), false, false),
            (Some(Turn::Key(false)), false, true),
        ];
        for (turn, active, on) in cases {
            // As in `reclaim`, the sync before first responder activates
            // nothing.
            let view = FakeView::new(true, |_| true);
            view.first.set(false);
            view.take_snapshot(&snapshot(ImeMode::Text, 0));
            assert!(!view.active.get());
            view.first.set(true);
            view.turn.set(turn.map(|turn| (0, turn)));
            view.activate_then_check();
            assert_eq!(view.active.get(), active, "{turn:?}");
            assert_eq!(view.text_on(), on, "{turn:?}");
        }
    }

    /// With no input context (before install's), a mode change stores the
    /// mode and says whether it changed, and makes no call.
    #[test]
    fn with_no_input_context_a_mode_change_makes_no_call() {
        let view = FakeView::new(true, |_| true);
        view.context.set(false);
        assert!(view.apply_mode(ImeMode::Text, false));
        assert!(!view.apply_mode(ImeMode::Text, false));
        assert_eq!(view.mode.get(), ImeMode::Text);
        assert!(view.take_calls().is_empty());
        assert!(!view.secure.held());
    }

    /// A mode change activates the input context only for a key window
    /// whose first responder is the view, as the window is after the
    /// change's other AppKit calls: here `Disabled` to `Password`, whose
    /// Roman call runs a turn that makes the window key or resigns it.
    #[test]
    fn a_mode_change_activates_the_context_only_when_due() {
        // (key, first responder, turn inside the Roman call, activated)
        let cases = [
            (true, true, None, true),
            (false, true, None, false),
            (true, false, None, false),
            (false, true, Some(Turn::Key(true)), true),
            (true, true, Some(Turn::Key(false)), false),
        ];
        for (key, first, turn, activated) in cases {
            let view = FakeView::new(key, |_| true);
            view.first.set(first);
            view.turn.set(turn.map(|turn| (0, turn)));
            view.take_snapshot(&snapshot(ImeMode::Password, 0));
            let case = format!("{key} {first} {turn:?} {:?}", view.take_calls());
            assert_eq!(view.active.get(), activated, "{case}");
            assert!(view.undue.borrow().is_empty(), "{case}");
        }
    }

    /// A composition's mode change (`Text` to `Password` with marked text)
    /// makes four AppKit calls: discard, deactivate, Roman, activate. A
    /// turn inside any of them that moves the window's key status or shuts
    /// the view leaves secure input held exactly while due, makes no
    /// activation that is not due, still tells the field once (the
    /// composition ended either way), and, with `sync`'s tail applied,
    /// leaves the input context active exactly while an activation is due.
    #[test]
    fn a_turn_inside_any_call_of_a_compositions_mode_change_is_followed() {
        let turns = [
            (false, Turn::Key(true)),
            (true, Turn::Key(false)),
            (true, Turn::Shut { synced: false }),
        ];
        for at in 0..4 {
            for (key, turn) in turns {
                let view = FakeView::new(key, |_| true);
                view.take_snapshot(&snapshot(ImeMode::Text, 0));
                composing(&view);
                view.turn.set(Some((at, turn)));
                view.take_snapshot(&snapshot(ImeMode::Password, 0));
                // None left: the turn ran inside a call. One left: the call
                // it waits for was not made (the window was not key).
                let inside = view.turn.take().is_none();
                if view.shut.get() {
                    view.apply_mode(ImeMode::Disabled, false);
                }
                let case = format!("{at} {key} {turn:?} {:?}", view.take_calls());
                assert_eq!(
                    view.secure.held(),
                    !view.shut.get() && view.key.get(),
                    "{case}"
                );
                assert!(view.undue.borrow().is_empty(), "{case}");
                assert_eq!(view.told.borrow().len(), 1, "{case}");
                if inside {
                    let (key, first) = view.key_and_first();
                    let due = activates(view.in_force(), key, first);
                    assert_eq!(view.active.get(), due, "{case}");
                }
            }
        }
    }

    /// Every order of the view's events (a snapshot's mode, the window
    /// made key or resigned, the view shut outside or inside the input
    /// context's event, and that event's return; and a snapshot whose take
    /// runs a turn, inside its first, second, third or fourth AppKit call,
    /// in which the window's key status moves or the view is shut) holds
    /// secure event input exactly while a password field has a key window
    /// and the view is not shut, and leaves the count balanced. The takes
    /// run the shipped `take_snapshot` and `apply_mode` ([`ModeView`]); the
    /// rest is the view's own rules (`sync`'s tail, `focus_changed`,
    /// `shut`). No activation is made unless it is due ([`activates`]: the
    /// mode in force on, a key window, the view its first responder, as
    /// the call is made), and the input context is never left active once
    /// the mode is `Disabled`.
    #[test]
    fn every_order_of_mode_key_and_shut_holds_secure_input_rightly() {
        use ImeMode::{Disabled, Password, Text};
        #[derive(Clone, Copy, Debug)]
        enum Step {
            Mode(ImeMode),
            Key(bool),
            Shut {
                handling: bool,
            },
            Return,
            /// A snapshot whose take sees the window made key or resigned.
            ModeAcrossKey(ImeMode, bool),
            /// A snapshot whose take sees the view shut.
            ModeAcrossShut(ImeMode),
        }
        let steps = [
            Step::Mode(Disabled),
            Step::Mode(Text),
            Step::Mode(Password),
            Step::Key(true),
            Step::Key(false),
            Step::Shut { handling: false },
            Step::Shut { handling: true },
            Step::Return,
            Step::ModeAcrossKey(Disabled, true),
            Step::ModeAcrossKey(Text, true),
            Step::ModeAcrossKey(Password, true),
            Step::ModeAcrossKey(Disabled, false),
            Step::ModeAcrossKey(Text, false),
            Step::ModeAcrossKey(Password, false),
            Step::ModeAcrossShut(Disabled),
            Step::ModeAcrossShut(Text),
            Step::ModeAcrossShut(Password),
        ];
        let rightly = |view: &FakeView, at: u8, order: &[Step]| {
            assert_eq!(
                view.secure.held(),
                !view.shut.get() && view.mode.get() == Password && view.key.get(),
                "{at} {order:?}"
            );
            let calls = view.take_calls();
            assert!(
                view.undue.borrow().is_empty(),
                "activated when not due: {at} {order:?} {calls:?} {:?}",
                view.undue.borrow()
            );
            assert!(
                !(view.active.get() && view.mode.get() == Disabled),
                "active while off: {at} {order:?} {calls:?}"
            );
        };
        // The AppKit call the across steps' turn runs inside.
        for (at, start) in (0..4).flat_map(|at| [(at, false), (at, true)]) {
            for n in 0..steps.len().pow(4) {
                let view = FakeView::new(start, record_secure);
                let mut order = Vec::new();
                let mut rest = n;
                for _ in 0..4 {
                    let step = steps[rest % steps.len()];
                    rest /= steps.len();
                    order.push(step);
                    match step {
                        Step::Mode(wanted) => view.take_snapshot(&snapshot(wanted, 0)),
                        Step::Key(on) => view.focus_changed(on),
                        Step::Shut { handling } => view.shut_now(!handling),
                        // `handle`'s return: its sync's tail.
                        Step::Return => {
                            if view.shut.get() {
                                view.apply_mode(Disabled, false);
                            }
                        }
                        Step::ModeAcrossKey(wanted, on) => {
                            view.turn.set(Some((at, Turn::Key(on))));
                            view.take_snapshot(&snapshot(wanted, 0));
                            // No call: the window moves after the sync.
                            if view.turn.take().is_some() {
                                view.focus_changed(on);
                            }
                        }
                        Step::ModeAcrossShut(wanted) => {
                            view.turn.set(Some((at, Turn::Shut { synced: false })));
                            view.take_snapshot(&snapshot(wanted, 0));
                            // No call: the view is shut after the sync.
                            let after = view.turn.take().is_some();
                            if after {
                                view.shut_now(false);
                            }
                            // Before the sync's tail, a view shut inside
                            // the take holds nothing.
                            rightly(&view, at, &order);
                            view.apply_mode(Disabled, false);
                        }
                    }
                    rightly(&view, at, &order);
                }
                drop(view);
                let calls = SECURE.with_borrow_mut(std::mem::take);
                assert!(
                    calls.iter().enumerate().all(|(i, &on)| on == (i % 2 == 0)),
                    "alternating from a take: {at} {order:?} {calls:?}"
                );
                assert_eq!(calls.len() % 2, 0, "balanced: {at} {order:?} {calls:?}");
            }
        }
    }

    /// The Roman input sources' identifier is AppKit's string, read through
    /// the hand-declared static, in a one-element array.
    #[test]
    fn the_roman_locales_are_appkits_identifier() {
        let locales = roman_locales();
        assert_eq!(locales.count(), 1);
        let id = locales.objectAtIndex(0);
        // SAFETY: as in `roman_locales`.
        let constant = unsafe { NSAllRomanInputSourcesLocaleIdentifier };
        assert!(
            std::ptr::eq(&raw const *id, constant),
            "the constant itself"
        );
        assert!(id.length() > 0);
        println!("NSAllRomanInputSourcesLocaleIdentifier = {id}");
    }

    /// A dropped input is logged by its kind and length, never its text;
    /// the empty composition is a mark with no text.
    #[test]
    fn a_dropped_inputs_log_shows_no_text() {
        let text = KeyText::new("hunter2");
        assert_eq!(
            shape(&TextInputEvent::Insert {
                text: text.clone(),
                replace: None
            }),
            ("insert", 7)
        );
        assert_eq!(
            shape(&TextInputEvent::Mark {
                text,
                selected: Utf16Range::new(0, 0),
                replace: None
            }),
            ("mark", 7)
        );
        assert_eq!(shape(&TextInputEvent::Unmark), ("unmark", 0));
        assert_eq!(shape(&cancelled()), ("mark", 0));
    }

    /// Every action the view answers for the menu bar.
    const MENU_ACTIONS: [MenuAction; 10] = [
        MenuAction::Undo,
        MenuAction::Redo,
        MenuAction::Cut,
        MenuAction::Copy,
        MenuAction::Paste,
        MenuAction::SelectAll,
        MenuAction::App,
        MenuAction::Minimize,
        MenuAction::Close,
        MenuAction::FullScreen,
    ];

    /// A view in a key window whose first responder it is, in `mode`, its
    /// snapshot taken and the calls that made cleared.
    fn menu_view(mode: ImeMode) -> FakeView {
        let view = FakeView::new(true, |_| true);
        view.take_snapshot(&snapshot(mode, 0));
        view.take_calls();
        view
    }

    /// The commit's and the menu's calls since the last look: the
    /// pasteboard read, the marked text discarded, a tell, a command, a
    /// beep and a press the menu took, in order.
    fn menu_calls(view: &FakeView) -> Vec<Call> {
        view.take_calls()
            .into_iter()
            .map(|(call, _)| call)
            .filter(|call| {
                matches!(
                    call,
                    Call::Read
                        | Call::Discard
                        | Call::Tell
                        | Call::Command(..)
                        | Call::Beep
                        | Call::Took(_)
                )
            })
            .collect()
    }

    /// The commit's unmark: it continues the composition it ends.
    fn commit() -> (TextInputEvent, TextFrom) {
        (
            TextInputEvent::Unmark,
            TextFrom {
                key: None,
                at: None,
                continues: true,
            },
        )
    }

    /// The OS time of the key-down AppKit is dispatching ([`key`]).
    fn at() -> KeyTime {
        KeyTime::from_secs(7.0)
    }

    /// The key-down AppKit is dispatching: a repeat or a first press.
    fn key(repeat: bool) -> KeyDown {
        KeyDown { repeat, at: at() }
    }

    /// The OS time of the key-down the view offers ([`offered`]).
    fn offered_at() -> KeyTime {
        KeyTime::from_secs(9.0)
    }

    /// A key-down the view offers to the menu, a newer one than [`key`]'s.
    fn offered(repeat: bool) -> KeyDown {
        KeyDown {
            repeat,
            at: offered_at(),
        }
    }

    /// A field's snapshot in `Text` with its one unit selected.
    fn selecting() -> ImeSnapshot {
        let mut selected = snapshot(ImeMode::Text, 0);
        if let Some(text) = &mut selected.text {
            text.utf16_len = 1;
            text.selected = Utf16Range::new(0, 1);
        }
        selected
    }

    /// Cut, Paste and Select All commit a composition before their
    /// command, in this order: the input context's marked text discarded,
    /// an unmark that continues the composition, then the command; the
    /// view holds no marked text after. A Paste reads the pasteboard before
    /// all of it. Undo, Redo, Copy and an app's item send their command and
    /// leave the composition alone.
    #[test]
    fn an_editing_command_commits_the_composition_before_it() {
        use Call::{Command as Sent, Discard, Read, Tell};
        for (action, command) in [
            (MenuAction::Cut, Command::Cut),
            (MenuAction::Paste, Command::Paste),
            (MenuAction::SelectAll, Command::SelectAll),
        ] {
            let view = menu_view(ImeMode::Text);
            composing(&view);
            let act = view.act(action, None, false);
            assert_eq!(
                act,
                Act::Send {
                    command,
                    commit: true
                },
                "{action:?}"
            );
            let read: &[Call] = if command == Command::Paste {
                &[Read]
            } else {
                &[]
            };
            assert_eq!(
                menu_calls(&view),
                [read, &[Discard, Tell, Sent(command, None)][..]].concat(),
                "{action:?}"
            );
            assert_eq!(*view.told.borrow(), [commit()], "{action:?}");
            assert_eq!(view.marked.get(), 0, "{action:?}");
        }
        for (action, command) in [
            (MenuAction::Undo, Command::Undo),
            (MenuAction::Redo, Command::Redo),
            (MenuAction::Copy, Command::Copy),
            (MenuAction::App, Command::App(CommandId(3))),
        ] {
            let view = menu_view(ImeMode::Text);
            composing(&view);
            view.act(action, Some(CommandId(3)), false);
            assert_eq!(menu_calls(&view), [Sent(command, None)], "{action:?}");
            assert!(view.told.borrow().is_empty(), "{action:?}");
            assert_eq!(view.marked.get(), 1, "{action:?}: still composing");
        }
        // The control: with nothing marked, nothing is committed.
        let view = menu_view(ImeMode::Text);
        view.act(MenuAction::Paste, None, false);
        assert_eq!(menu_calls(&view), [Read, Sent(Command::Paste, None)]);
    }

    /// A Paste reads the pasteboard on the main thread, before the commit,
    /// and its text goes down the channel with the command, in every mode
    /// (a list may take a paste). A pasteboard with no text refuses it: a
    /// beep (none for a held chord's repeat), no command, and the
    /// composition left alone. No other action reads the pasteboard.
    #[test]
    fn a_paste_carries_the_text_read_before_the_commit() {
        use Call::{Beep, Command as Sent, Discard, Read, Tell};
        for mode in [ImeMode::Disabled, ImeMode::Text, ImeMode::Password] {
            let view = menu_view(mode);
            view.hold(Some("a\nb"));
            view.act(MenuAction::Paste, None, false);
            assert_eq!(
                menu_calls(&view),
                [Read, Sent(Command::Paste, None)],
                "{mode:?}"
            );
            assert_eq!(*view.pasted.borrow(), ["a\nb"], "{mode:?}");
        }
        let view = menu_view(ImeMode::Text);
        composing(&view);
        view.hold(None);
        for (current, beeps) in [
            (Some(key(false)), true),
            (Some(key(true)), false),
            (None, true),
        ] {
            view.current.set(current);
            assert_eq!(view.act(MenuAction::Paste, None, false), Act::Refuse);
            let calls: &[Call] = if beeps { &[Read, Beep] } else { &[Read] };
            assert_eq!(menu_calls(&view), calls, "{current:?}");
        }
        assert_eq!(view.marked.get(), 1, "the composition is left alone");
        assert!(view.told.borrow().is_empty() && view.pasted.borrow().is_empty());
        // The control: text on the pasteboard commits, then sends it.
        view.hold(Some("x"));
        view.current.set(Some(key(false)));
        view.act(MenuAction::Paste, None, false);
        assert_eq!(
            menu_calls(&view),
            [Read, Discard, Tell, Sent(Command::Paste, Some(at()))]
        );
        assert_eq!(*view.pasted.borrow(), ["x"]);
        for action in [
            MenuAction::Undo,
            MenuAction::Redo,
            MenuAction::Cut,
            MenuAction::Copy,
            MenuAction::SelectAll,
        ] {
            view.act(action, None, false);
            assert!(!menu_calls(&view).contains(&Read), "{action:?}");
        }
    }

    /// A Paste makes the window's owed host calls just before its read, so
    /// a Copy the window's thread handed over is on the pasteboard first;
    /// a refused Paste too. No other action makes them.
    #[test]
    fn a_paste_makes_the_owed_calls_before_its_read() {
        let order = |view: &FakeView| -> Vec<Call> {
            view.take_calls()
                .into_iter()
                .map(|(call, _)| call)
                .filter(|call| matches!(call, Call::Calls | Call::Read))
                .collect()
        };
        let view = menu_view(ImeMode::Text);
        composing(&view);
        for pasteboard in [Some("x"), None] {
            view.hold(pasteboard);
            view.act(MenuAction::Paste, None, false);
            assert_eq!(order(&view), [Call::Calls, Call::Read], "{pasteboard:?}");
        }
        for action in [
            MenuAction::Undo,
            MenuAction::Redo,
            MenuAction::Cut,
            MenuAction::Copy,
            MenuAction::SelectAll,
        ] {
            view.act(action, None, false);
            assert!(order(&view).is_empty(), "{action:?}");
        }
    }

    /// The owed calls, the read, the commit, the command and the beep a
    /// menu action makes, in order.
    fn paste_calls(view: &FakeView) -> Vec<Call> {
        view.take_calls()
            .into_iter()
            .map(|(call, _)| call)
            .filter(|call| {
                matches!(
                    call,
                    Call::Calls
                        | Call::Read
                        | Call::Discard
                        | Call::Tell
                        | Call::Command(..)
                        | Call::Beep
                )
            })
            .collect()
    }

    /// A Paste carries the number of the last clipboard write the host
    /// took, sampled after the owed calls and before the read (the fake's
    /// calls move it to 1, its read to 2): the window then knows which of
    /// its writes the read could have seen. A refused Paste sends nothing;
    /// a held chord's repeat says so; every other command carries 0.
    #[test]
    fn a_paste_carries_the_number_read_after_the_owed_calls() {
        use Call::{Calls, Command as Sent, Read};
        let view = menu_view(ImeMode::Text);
        view.act(MenuAction::Paste, None, false);
        assert_eq!(
            paste_calls(&view),
            [Calls, Read, Sent(Command::Paste, None)]
        );
        assert_eq!(view.taken.get(), 2, "the read came after the sample");
        assert_eq!(view.sent.take(), [(Command::Paste, 1, false)]);
        view.hold(None);
        view.taken.set(0);
        assert_eq!(view.act(MenuAction::Paste, None, false), Act::Refuse);
        assert!(view.sent.take().is_empty(), "a refused Paste sends nothing");
        view.hold(Some("x"));
        view.taken.set(0);
        view.current.set(Some(key(true)));
        view.act(MenuAction::Paste, None, false);
        assert_eq!(view.sent.take(), [(Command::Paste, 1, true)], "a repeat");
        view.current.set(None);
        view.taken.set(0);
        for action in [
            MenuAction::Undo,
            MenuAction::Redo,
            MenuAction::Cut,
            MenuAction::Copy,
            MenuAction::SelectAll,
            MenuAction::App,
        ] {
            view.take_snapshot(&selecting());
            view.act(action, Some(CommandId(2)), false);
            let sent = view.sent.take();
            assert_eq!(sent.len(), 1, "{action:?}");
            assert_eq!(sent[0].1, 0, "{action:?} carries no mark");
            assert!(!sent[0].2, "{action:?}: a click is no repeat");
        }
        let _ = view.take_calls();
        assert_eq!(view.taken.get(), 0, "no other action makes the calls");
    }

    /// A pasteboard text longer than the host's ceiling is refused as one
    /// with none: a beep (not for a repeat), no command and the composition
    /// left alone. The held press's repeats are refused with no owed calls
    /// and no read, and a fresh press reads again. A text of exactly the
    /// ceiling is sent whole, and a repeat of that press reads again. Any
    /// fresh press ends a refused hold, not only a Paste's: the menu's
    /// (a Copy) and a typed one.
    #[test]
    fn a_paste_past_the_ceiling_is_refused_at_the_host() {
        use Call::{Beep, Calls, Command as Sent, Discard, Read, Tell};
        let view = menu_view(ImeMode::Text);
        composing(&view);
        view.hold(Some(&"x".repeat(PASTE_CEILING + 1)));
        view.current.set(Some(key(false)));
        assert_eq!(view.act(MenuAction::Paste, None, false), Act::Refuse);
        assert_eq!(paste_calls(&view), [Calls, Read, Beep]);
        view.current.set(Some(key(true)));
        for _ in 0..2 {
            assert_eq!(view.act(MenuAction::Paste, None, false), Act::Refuse);
            let calls = paste_calls(&view);
            assert!(
                calls.is_empty(),
                "a repeat: no beep, calls or read {calls:?}"
            );
        }
        assert!(view.sent.borrow().is_empty() && view.pasted.borrow().is_empty());
        assert!(view.told.borrow().is_empty());
        assert_eq!(view.marked.get(), 1, "the composition is left alone");
        view.current.set(Some(key(false)));
        assert_eq!(view.act(MenuAction::Paste, None, false), Act::Refuse);
        assert_eq!(paste_calls(&view), [Calls, Read, Beep], "a fresh press");
        view.hold(Some(&"x".repeat(PASTE_CEILING)));
        view.current.set(Some(key(false)));
        assert!(matches!(
            view.act(MenuAction::Paste, None, false),
            Act::Send { .. }
        ));
        assert_eq!(
            paste_calls(&view),
            [Calls, Read, Discard, Tell, Sent(Command::Paste, Some(at()))]
        );
        assert_eq!(view.pasted.borrow()[0].len(), PASTE_CEILING, "whole");
        view.current.set(Some(key(true)));
        view.act(MenuAction::Paste, None, false);
        assert_eq!(
            paste_calls(&view),
            [Calls, Read, Sent(Command::Paste, Some(at()))],
            "the control: a repeat of a press that pasted reads"
        );
        view.hold(Some(&"x".repeat(PASTE_CEILING + 1)));
        view.current.set(Some(key(false)));
        assert_eq!(view.act(MenuAction::Paste, None, false), Act::Refuse);
        assert_eq!(paste_calls(&view), [Calls, Read, Beep], "refused again");
        view.act(MenuAction::Copy, None, false);
        let _ = view.take_calls();
        view.current.set(Some(key(true)));
        assert_eq!(view.act(MenuAction::Paste, None, false), Act::Refuse);
        assert_eq!(paste_calls(&view), [Calls, Read], "after a fresh Copy");
        assert!(!view.menu_repeat(9, false), "a typed press is not dropped");
        assert_eq!(view.act(MenuAction::Paste, None, false), Act::Refuse);
        assert_eq!(paste_calls(&view), [Calls, Read], "after a typed press");
    }

    /// While the input context has an event the view never calls into it
    /// and takes no snapshot: an editing command goes alone, and the UI
    /// thread ends the composition as the command reaches the field.
    #[test]
    fn inside_the_input_contexts_event_a_command_goes_alone() {
        let view = menu_view(ImeMode::Text);
        composing(&view);
        view.handling.set(true);
        view.pending.set(Some(snapshot(ImeMode::Password, 0)));
        view.act(MenuAction::Paste, None, false);
        assert_eq!(
            menu_calls(&view),
            [Call::Read, Call::Command(Command::Paste, None)]
        );
        assert!(view.told.borrow().is_empty());
        assert_eq!(view.marked.get(), 1);
        assert!(view.pending.take().is_some(), "no snapshot taken");
    }

    /// An action takes the latest snapshot before it reads the state: Copy
    /// in a field that has turned secure beeps and sends nothing; Paste in
    /// a field the focus has left commits nothing (the mode change ended
    /// the composition).
    #[test]
    fn an_action_reads_the_state_after_the_latest_snapshot() {
        let view = menu_view(ImeMode::Text);
        view.act(MenuAction::Copy, None, false);
        assert_eq!(
            menu_calls(&view),
            [Call::Command(Command::Copy, None)],
            "the control"
        );
        view.pending.set(Some(snapshot(ImeMode::Password, 0)));
        assert_eq!(view.act(MenuAction::Copy, None, false), Act::Refuse);
        assert_eq!(menu_calls(&view), [Call::Beep]);
        let view = menu_view(ImeMode::Text);
        composing(&view);
        view.pending.set(Some(snapshot(ImeMode::Disabled, 0)));
        view.act(MenuAction::Paste, None, false);
        assert!(
            !menu_calls(&view).contains(&Call::Tell),
            "no commit: the mode change ended the composition"
        );
        assert!(view.told.borrow().is_empty());
    }

    /// In a password field Cut and Copy send nothing and beep once per
    /// press: a repeat of the chord is silent and a menu click beeps. The
    /// composition is left alone, and Paste goes on after the commit,
    /// stamped by the key that raised it.
    #[test]
    fn a_password_field_beeps_for_cut_and_copy_once_per_press() {
        use Call::{Beep, Command as Sent, Discard, Read, Tell};
        let view = menu_view(ImeMode::Password);
        composing(&view);
        for action in [MenuAction::Cut, MenuAction::Copy] {
            for (current, beeps) in [
                (Some(key(false)), true),
                (Some(key(true)), false),
                (None, true),
            ] {
                view.current.set(current);
                assert_eq!(view.act(action, None, false), Act::Refuse);
                let calls: &[Call] = if beeps { &[Beep] } else { &[] };
                assert_eq!(menu_calls(&view), calls, "{action:?} {current:?}");
            }
        }
        assert_eq!(view.marked.get(), 1, "left alone");
        view.current.set(Some(key(false)));
        view.act(MenuAction::Paste, None, false);
        assert_eq!(
            menu_calls(&view),
            [Read, Discard, Tell, Sent(Command::Paste, Some(at()))]
        );
    }

    /// An app's item sends one command per press: a held chord's repeat
    /// sends nothing and beeps for nothing, in a field or not, while an
    /// Edit item's repeat sends again.
    #[test]
    fn an_apps_item_runs_once_per_press() {
        use Call::Command as Sent;
        for mode in [ImeMode::Disabled, ImeMode::Text] {
            let view = menu_view(mode);
            let remove = Some(CommandId(1));
            view.current.set(Some(key(false)));
            assert!(matches!(
                view.act(MenuAction::App, remove, false),
                Act::Send { .. }
            ));
            assert_eq!(
                menu_calls(&view),
                [Sent(Command::App(CommandId(1)), Some(at()))]
            );
            view.current.set(Some(key(true)));
            assert_eq!(view.act(MenuAction::App, remove, false), Act::Nothing);
            assert!(
                menu_calls(&view).is_empty(),
                "{mode:?}: a repeat sends nothing"
            );
            view.act(MenuAction::Undo, None, false);
            assert_eq!(
                menu_calls(&view),
                [Sent(Command::Undo, Some(at()))],
                "{mode:?}"
            );
        }
    }

    /// A chord's commit and command carry its key-down's OS time: inside
    /// an offer the offered key-down's, kept as the offer started (not the
    /// current event's, which is not read), outside one the current
    /// event's; a click carries none. The offered key's repeat flag rules
    /// an app's item, and the action ends the offer. The press the menu
    /// took is told after the command, with the same time.
    #[test]
    fn a_chords_commit_and_command_carry_its_key_time() {
        use Call::{Command as Sent, Discard, Tell, Took};
        let stamped = |at| TextFrom {
            key: None,
            at,
            continues: true,
        };
        let view = menu_view(ImeMode::Text);
        composing(&view);
        view.current.set(Some(key(false)));
        view.act(MenuAction::Paste, None, false);
        assert_eq!(
            menu_calls(&view),
            [Call::Read, Discard, Tell, Sent(Command::Paste, Some(at()))]
        );
        assert_eq!(
            view.told.take(),
            [(TextInputEvent::Unmark, stamped(Some(at())))],
            "the commit's unmark keeps the key's time"
        );
        composing(&view);
        let taken = view.offer(8, offered(false), true, true, || {
            view.act(MenuAction::SelectAll, None, false);
            assert_eq!(view.offered.get(), None, "the action ended the offer");
            true
        });
        assert!(taken);
        assert_eq!(
            menu_calls(&view),
            [
                Discard,
                Tell,
                Sent(Command::SelectAll, Some(offered_at())),
                Took(offered_at())
            ],
            "the offered key's time, not the current event's"
        );
        assert_eq!(
            view.told.take(),
            [(TextInputEvent::Unmark, stamped(Some(offered_at())))]
        );
        view.offer(8, offered(true), true, true, || {
            assert_eq!(
                view.act(MenuAction::App, Some(CommandId(1)), false),
                Act::Nothing,
                "the offered key repeats"
            );
            true
        });
        assert_eq!(menu_calls(&view), [Took(offered_at())], "no command");
        // The control: a click, with no key-down current, carries no time.
        view.current.set(None);
        composing(&view);
        view.act(MenuAction::Cut, None, false);
        assert_eq!(menu_calls(&view), [Discard, Tell, Sent(Command::Cut, None)]);
        assert_eq!(view.told.take(), [(TextInputEvent::Unmark, stamped(None))]);
    }

    /// An offer in a key window takes the latest snapshot first (ruling
    /// (b)): a field the focus has left ungreys an app's item whose chord a
    /// field types, so the menu takes it. Without Command or a key window
    /// no snapshot is taken.
    #[test]
    fn an_offer_takes_the_latest_snapshot_first() {
        let view = menu_view(ImeMode::Text);
        let remove = |view: &FakeView| view.validate(MenuAction::App, None, true, false);
        assert!(!remove(&view), "greyed while the field has the focus");
        view.pending.set(Some(snapshot(ImeMode::Disabled, 0)));
        for (command, window_key) in [(false, true), (true, false)] {
            assert!(!view.offer(8, offered(false), command, window_key, || true));
            assert!(
                view.pending.take().is_some(),
                "{command} {window_key}: no snapshot taken"
            );
            view.pending.set(Some(snapshot(ImeMode::Disabled, 0)));
        }
        let taken = view.offer(8, offered(false), true, true, || {
            assert_eq!(view.mode.get(), ImeMode::Disabled, "taken first");
            remove(&view)
        });
        assert!(taken, "the menu takes Command-Delete with no field");
        assert!(view.pending.take().is_none());
    }

    /// A shut view sends nothing, beeps for nothing and enables none of its
    /// items, offered or not; an app's action from no item of the bar does
    /// nothing; a window's action goes on when the window can do it and
    /// beeps when it cannot.
    #[test]
    fn a_shut_view_no_item_and_a_window_that_cannot() {
        let view = menu_view(ImeMode::Text);
        composing(&view);
        view.shut.set(true);
        for action in MENU_ACTIONS {
            assert_eq!(view.act(action, Some(CommandId(1)), true), Act::Nothing);
            assert!(!view.validate(action, None, false, true), "{action:?}");
            view.offered.set(Some(offered(false)));
            assert!(
                !view.validate(action, None, false, true),
                "{action:?} offered"
            );
        }
        let calls = menu_calls(&view);
        assert!(
            !calls
                .iter()
                .any(|call| matches!(call, Call::Command(..) | Call::Beep)),
            "{calls:?}"
        );
        let view = menu_view(ImeMode::Text);
        assert_eq!(view.act(MenuAction::App, None, false), Act::Nothing);
        assert!(menu_calls(&view).is_empty(), "no item of the bar");
        for action in [
            MenuAction::Minimize,
            MenuAction::Close,
            MenuAction::FullScreen,
        ] {
            assert_eq!(view.act(action, None, true), Act::Window, "{action:?}");
            assert!(menu_calls(&view).is_empty(), "{action:?}");
            assert_eq!(view.act(action, None, false), Act::Refuse, "{action:?}");
            assert_eq!(menu_calls(&view), [Call::Beep], "{action:?}");
        }
    }

    /// Validation reads the mode and the selection the view holds and
    /// takes no snapshot. In a field Cut and Copy follow the selection,
    /// and an app's item whose chord a field types is greyed; in a password
    /// field Cut and Copy are greyed; with no text focus both are enabled;
    /// the window's items take the window's answer.
    #[test]
    fn validation_reads_what_the_view_holds_and_takes_no_snapshot() {
        use MenuAction::{App, Copy, Cut, Minimize, Paste};
        let view = menu_view(ImeMode::Text);
        assert!(!view.validate(Copy, None, false, false), "nothing selected");
        view.take_snapshot(&selecting());
        assert!(view.validate(Cut, None, false, false) && view.validate(Copy, None, false, false));
        view.pending.set(Some(snapshot(ImeMode::Password, 0)));
        assert!(
            view.validate(Copy, None, false, false),
            "by the mode it holds"
        );
        assert!(view.pending.take().is_some(), "no snapshot taken");
        assert!(
            !view.validate(App, None, true, false),
            "Command-Delete in a field"
        );
        assert!(view.validate(App, None, false, false), "the control");
        let view = menu_view(ImeMode::Password);
        view.take_snapshot(&{
            let mut secure = selecting();
            if let Some(text) = &mut secure.text {
                text.secure = true;
            }
            secure
        });
        assert!(
            !view.validate(Copy, None, false, false),
            "a password, selected"
        );
        assert!(view.validate(Paste, None, false, false));
        assert!(!view.validate(App, None, true, false));
        let view = menu_view(ImeMode::Disabled);
        assert!(view.validate(Copy, None, false, false), "a list copies");
        assert!(
            view.validate(App, None, true, false),
            "no field: Command-Delete"
        );
        assert!(!view.validate(Minimize, None, false, false));
        assert!(
            view.validate(Minimize, None, false, true),
            "the window's answer"
        );
    }

    /// An app's item answers by the bits the window published for it, at
    /// the places its tag names: a gated item the window disabled is greyed,
    /// while offered too (its typed chord goes on to the window as a
    /// key-down), and enabling it ungreys it; a checkable item shows the
    /// window's check mark; an item neither gated nor checkable keeps its
    /// answer and gets no mark; a field's chord stays greyed in a field
    /// whatever the bits say.
    #[test]
    fn an_app_item_answers_by_the_window_s_words() {
        use MenuAction::App;
        let tag = |gated, checkable| {
            Some(ItemTag {
                id: CommandId(1),
                gated,
                checkable,
            })
        };
        let (gated, checkable, plain) = (tag(Some(3), None), tag(None, Some(5)), tag(None, None));
        let view = menu_view(ImeMode::Disabled);
        assert!(view.validate(App, gated, false, false), "enabled at first");
        assert_eq!(view.sendable(gated), Some(CommandId(1)), "sends");
        assert_eq!(
            view.check_mark(checkable),
            Some(false),
            "unchecked at first"
        );
        view.words.publish(!(1 << 3), 1 << 5);
        assert!(!view.validate(App, gated, false, false), "disabled");
        assert_eq!(
            view.sendable(gated),
            None,
            "a click on a menu open across the change sends nothing"
        );
        assert_eq!(view.sendable(checkable), Some(CommandId(1)), "not gated");
        assert_eq!(view.sendable(None), None, "no item of the bar");
        view.offered.set(Some(offered(false)));
        assert!(
            !view.validate(App, gated, false, false),
            "disabled, offered"
        );
        view.offered.set(None);
        assert!(
            view.validate(App, tag(Some(4), None), false, false),
            "its neighbour"
        );
        assert_eq!(view.check_mark(checkable), Some(true), "checked");
        assert!(view.validate(App, checkable, false, false), "not gated");
        assert_eq!(view.check_mark(gated), None, "not checkable: no mark");
        assert!(view.validate(App, plain, false, false));
        assert_eq!(view.check_mark(plain), None);
        assert_eq!(view.check_mark(None), None, "no item of the bar");
        view.words.publish(u64::MAX, 0);
        assert!(view.validate(App, gated, false, false), "enabled again");
        assert_eq!(view.sendable(gated), Some(CommandId(1)), "sends again");
        assert_eq!(view.check_mark(checkable), Some(false), "unchecked again");
        let view = menu_view(ImeMode::Text);
        assert!(!view.validate(App, gated, true, false), "a field's chord");
    }

    /// The view offers a chord to the menu only with Command held, in its
    /// key window, one offer at a time, while not shut. Inside the offer an
    /// item whose action checks again as it runs is enabled (a password's
    /// Copy); the action ends the offer before it runs; the offer ends on
    /// every way out of the menu's call, a panic included. A first press
    /// the menu took has its key-up dropped and its repeats too, until a
    /// fresh press of the key; a repeat the menu took leaves the press with
    /// winit, and a chord the menu declined stays winit's.
    #[test]
    fn an_offer_validates_as_one_and_stops_what_the_menu_took() {
        const C: u16 = 8;
        const V: u16 = 9;
        let view = menu_view(ImeMode::Password);
        assert!(
            !view.validate(MenuAction::Copy, None, false, false),
            "greyed outside an offer"
        );
        let taken = view.offer(C, offered(false), true, true, || {
            assert!(view.offered.get().is_some(), "offering");
            assert!(
                view.validate(MenuAction::Copy, None, false, false),
                "yes inside"
            );
            let nested = view.offer(C, offered(false), true, true, || -> bool {
                panic!("no offer inside an offer")
            });
            assert!(!nested);
            view.current.set(Some(key(false)));
            assert_eq!(view.act(MenuAction::Copy, None, false), Act::Refuse);
            assert!(view.offered.get().is_none(), "the action ended the offer");
            true
        });
        assert!(taken);
        assert!(view.offered.get().is_none(), "over");
        assert_eq!(menu_calls(&view), [Call::Beep, Call::Took(offered_at())]);
        assert!(view.stopped.get().contains(C), "its key-up is dropped");
        assert!(view.menu_repeat(C, true), "a repeat is dropped");
        assert!(view.menu_repeat(C, true), "and the next");
        assert!(!view.menu_repeat(C, false), "a fresh press is not");
        assert!(!view.menu_repeat(C, true), "nor its repeats");
        // A repeat the menu took: winit reported the press, and keeps its
        // release; a declined chord is winit's too.
        assert!(view.offer(V, offered(true), true, true, || true));
        assert!(!view.stopped.get().contains(V) && !view.menu_taken.get().contains(V));
        assert!(!view.offer(V, offered(false), true, true, || false));
        assert!(!view.stopped.get().contains(V) && !view.menu_taken.get().contains(V));
        // Not offered: no Command, a window that is not key, a shut view.
        let asked = Cell::new(0);
        let menu = || {
            asked.set(asked.get() + 1);
            true
        };
        assert!(!view.offer(V, offered(false), false, true, menu));
        assert!(!view.offer(V, offered(false), true, false, menu));
        view.shut.set(true);
        assert!(!view.offer(V, offered(false), true, true, menu));
        assert_eq!(asked.get(), 0, "the menu was never asked");
        view.shut.set(false);
        // A menu call that unwinds ends the offer.
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            view.offer(V, offered(false), true, true, || -> bool {
                panic!("the menu unwinds")
            })
        }));
        assert!(unwound.is_err());
        assert!(view.offered.get().is_none(), "ended on the way out");
        assert!(
            view.offer(V, offered(false), true, true, || true),
            "offered again"
        );
    }

    /// Every press the menu takes is told to the window once, with the
    /// offered key-down's time, whatever its item did: a password field's
    /// Copy that beeps, a Minimize the window runs, an app item's repeat
    /// that sends nothing, and an item whose action never reaches the view
    /// (AppKit's own, as Hide Others). A press the menu declined, and an
    /// action outside an offer (a click), tell nothing.
    #[test]
    fn every_press_the_menu_takes_is_told_once() {
        use Call::{Beep, Took};
        let at = offered_at();
        let password = menu_view(ImeMode::Password);
        assert!(password.offer(8, offered(false), true, true, || {
            assert_eq!(password.act(MenuAction::Copy, None, false), Act::Refuse);
            true
        }));
        assert_eq!(menu_calls(&password), [Beep, Took(at)], "a password's Copy");
        let view = menu_view(ImeMode::Text);
        assert!(view.offer(46, offered(false), true, true, || {
            assert_eq!(view.act(MenuAction::Minimize, None, true), Act::Window);
            true
        }));
        assert_eq!(menu_calls(&view), [Took(at)], "a Minimize that runs");
        assert!(view.offer(40, offered(true), true, true, || {
            let remove = Some(CommandId(1));
            assert_eq!(view.act(MenuAction::App, remove, false), Act::Nothing);
            true
        }));
        assert_eq!(menu_calls(&view), [Took(at)], "an app item's repeat");
        assert!(view.offer(4, offered(false), true, true, || true));
        assert_eq!(menu_calls(&view), [Took(at)], "AppKit's own item");
        // The controls: a press the menu declined, and a click's action.
        assert!(!view.offer(4, offered(false), true, true, || false));
        view.current.set(None);
        assert_eq!(view.act(MenuAction::Minimize, None, false), Act::Refuse);
        assert_eq!(menu_calls(&view), [Beep], "nothing told");
    }

    /// A composition's host half (module doc, "A key-down", steps 3 and
    /// 4): while text is marked, a key-down without Command goes to the
    /// input context, which takes it into the composition, and no further:
    /// winit gets no key event, and the key-up is dropped. A Command chord
    /// the menu takes meanwhile still arrives as its command, stamped with
    /// its key's time, and the press is told. Today's routing, pinned so a
    /// change to it shows; what the core does with such a key is not
    /// pinned here. The route's other ways, each pinned: a key the context
    /// neither takes nor calls back for goes to winit whole and is winit's
    /// (its key-up goes too); one that raised a selector goes on with its
    /// note; a repeat of the press the menu took goes nowhere; with no text
    /// focus a key goes to winit whole, but a repeat of a press the text
    /// system used is dropped. The modifier flags are read only for a key
    /// handed to the input context.
    #[test]
    fn a_key_during_a_composition_goes_to_the_input_context_alone() {
        use Call::{Command as Sent, Took};
        const A: u16 = 0;
        let view = menu_view(ImeMode::Text);
        composing(&view);
        let handed = Cell::new(0);
        let read = Cell::new(0);
        let forwarded = RefCell::new(Vec::new());
        // How the input context answers the key: it takes it, a text
        // callback runs (`setMarkedText:` for it), a selector is recorded.
        let route = |view: &FakeView, code: u16, repeat: bool, answer: (bool, bool, bool)| {
            let (took, calls_back, selects) = answer;
            view.route_key_down(
                code,
                repeat,
                || {
                    read.set(read.get() + 1);
                    Modifiers::default()
                },
                |mut run| {
                    handed.set(handed.get() + 1);
                    if calls_back {
                        run.text();
                    }
                    if selects {
                        assert!(run.selector(None));
                    }
                    (took, Some(run))
                },
                |note| forwarded.borrow_mut().push(note),
            );
        };
        let composes = (true, true, false);
        let passes = (false, false, false);
        route(&view, A, false, composes);
        assert_eq!(handed.take(), 1, "the input context had the key");
        let sent = forwarded.take();
        assert!(sent.is_empty(), "no key event: {sent:?}");
        assert!(view.stopped.get().contains(A), "its key-up is dropped");
        assert_eq!(view.marked.get(), 1, "the composition goes on");
        assert!(view.offer(8, offered(false), true, true, || {
            assert!(matches!(
                view.act(MenuAction::Copy, None, false),
                Act::Send { .. }
            ));
            true
        }));
        let at = offered_at();
        assert_eq!(
            menu_calls(&view),
            [Sent(Command::Copy, Some(at)), Took(at)],
            "the chord's command, then the press"
        );
        assert_eq!(view.marked.get(), 1, "a Copy leaves the composition");
        route(&view, A, false, passes);
        assert_eq!(handed.take(), 1);
        assert_eq!(forwarded.take(), [None], "the control: a key it passed");
        assert!(
            !view.stopped.get().contains(A),
            "winit's: it keeps its key-up"
        );
        route(&view, A, false, (true, false, true));
        assert_eq!(handed.take(), 1);
        let noted = Some(KeyNote::new(u32::from(A)));
        assert_eq!(forwarded.take(), [noted], "a selector: on with its note");
        // A repeat of the press the menu took (the Cmd-C above) goes nowhere.
        route(&view, 8, true, composes);
        assert_eq!(handed.take(), 0, "the menu's repeat: not handed");
        assert!(forwarded.take().is_empty(), "the menu's repeat: not sent");
        let off = menu_view(ImeMode::Disabled);
        route(&off, A, false, composes);
        assert_eq!(handed.take(), 0, "no text focus: no input context");
        assert_eq!(forwarded.take(), [None], "the control: whole to winit");
        // With no text focus, a repeat of a press the text system used is
        // dropped, and a repeat of one it did not use goes on.
        off.stop(A, false);
        route(&off, A, true, composes);
        assert!(forwarded.take().is_empty(), "a used press's repeat");
        route(&off, A + 1, true, composes);
        assert_eq!(forwarded.take(), [None], "the control: another key's");
        // The modifier flags are read for each of the three keys handed
        // over, and for no other.
        assert_eq!(read.get(), 3, "the modifiers, read only when handed");
    }

    /// The menu's presses ([`KeySet::menu_drops`]): a repeat of one is
    /// dropped, in every mode, until a fresh press of its key, which is no
    /// longer the menu's (also after a release that never came); a typed
    /// key's repeats, never the menu's, still reach the text system.
    #[test]
    fn a_menu_press_drops_its_repeats_until_a_fresh_press() {
        let mut taken = KeySet::default();
        taken.insert(8);
        assert!(taken.menu_drops(8, true), "a repeat of the menu's press");
        assert!(taken.menu_drops(8, true), "and the next");
        assert!(!taken.menu_drops(4, true), "a typed key's repeat goes on");
        assert!(!taken.menu_drops(8, false), "a fresh press takes it back");
        assert!(!taken.menu_drops(8, true), "and repeats again");
        assert_eq!(taken, KeySet::default());
        taken.insert(200);
        assert!(!taken.menu_drops(200, true), "past the codes");
    }

    /// A menu command, the validation of each item, an offer and a
    /// key-down's check of the menu's presses allocate nothing on the main
    /// thread (the fake's own log has room set aside) but a Paste's text,
    /// which the pasteboard's read makes (here the fake's): one allocation
    /// per Paste, moved on to the channel. The view's AppKit calls and the
    /// host's send are outside this count: the host's send is kui-app's
    /// `a_view_command_takes_no_number_and_allocates_nothing`.
    #[test]
    fn menu_actions_allocate_nothing_but_the_paste() {
        let view = menu_view(ImeMode::Text);
        view.take_snapshot(&selecting());
        view.calls.borrow_mut().reserve(256);
        view.told.borrow_mut().reserve(64);
        view.pasted.borrow_mut().reserve(64);
        view.sent.borrow_mut().reserve(256);
        let before = crate::alloc_counter::thread_snapshot();
        drop(std::hint::black_box(Box::new(0_u64)));
        let planted = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert_eq!(planted.allocs, 1, "the counter counts");
        let before = crate::alloc_counter::thread_snapshot();
        for _ in 0..8 {
            view.marked.set(1);
            view.current.set(Some(key(false)));
            view.act(MenuAction::Paste, None, false);
            view.act(MenuAction::Undo, None, false);
            view.act(MenuAction::App, Some(CommandId(2)), false);
            for action in MENU_ACTIONS {
                std::hint::black_box(view.validate(action, None, true, true));
            }
            view.offer(8, offered(false), true, true, || {
                view.act(MenuAction::Copy, None, false);
                true
            });
            view.menu_repeat(8, true);
            view.menu_repeat(8, false);
        }
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert_eq!(
            (delta.allocs, delta.deallocs, delta.alloc_bytes),
            (8, 0, 8 * "pasted".len()),
            "the menu's work allocated past the pastes' text: {delta:?}"
        );
        assert!(view.told.borrow().len() >= 8, "the commits ran");
        assert_eq!(view.pasted.borrow().len(), 8, "each Paste carried its text");
    }

    /// Each of the 16 names in `mods_of`'s table is built here from its
    /// index's bits (Command 0, Control 1, Option 2, Shift 3, joined by `+`
    /// in that order, `none` for none) and read back through `mods_of`,
    /// with and without the flags it leaves out. The view's check
    /// (`each_line_names_its_modifiers`) reads only three of the names, so
    /// a misnamed entry among the other 13 passed it (council c1 re-check
    /// 3, N1).
    #[test]
    fn each_mods_name_is_built_from_its_bits() {
        let bits = [
            (NSEventModifierFlags::Command, "cmd"),
            (NSEventModifierFlags::Control, "ctrl"),
            (NSEventModifierFlags::Option, "opt"),
            (NSEventModifierFlags::Shift, "shift"),
        ];
        let left_out = NSEventModifierFlags::Function
            | NSEventModifierFlags::NumericPad
            | NSEventModifierFlags::CapsLock;
        for index in 0..16_usize {
            let mut flags = NSEventModifierFlags::empty();
            let mut names = Vec::new();
            for (at, (flag, name)) in bits.into_iter().enumerate() {
                if index & (1 << at) != 0 {
                    flags |= flag;
                    names.push(name);
                }
            }
            let expected = if names.is_empty() {
                "none".to_owned()
            } else {
                names.join("+")
            };
            assert_eq!(mods_of(flags), expected, "entry {index}");
            assert_eq!(
                mods_of(flags | left_out),
                expected,
                "entry {index}, with the function, keypad and Caps Lock flags"
            );
        }
    }
}
