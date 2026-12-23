//! Canonical definition and placement state for one terminal session.
//!
//! This module owns the state half of transactional image mutation. The
//! ordering seam clones a [`CanonicalImageState`], applies a whole read to the
//! clone, and swaps it in only after every mutation succeeds, so a quota,
//! validation, or protocol failure leaves the prior committed state and its
//! counters exactly as they were.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use scribe_common::terminal_images::{
    CellExtent, ImageLimits, PixelRect, PlaceholderMetadata, TerminalCellAnchor,
    TerminalImageCellClip, TerminalImageDefinition, TerminalImageDelete, TerminalImageDeleteScope,
    TerminalImageGeneration, TerminalImageId, TerminalImagePlacement, TerminalImagePlacementKind,
    TerminalImageProtocol, TerminalImageRejectionReason, TerminalPlacementId, TerminalScreenKind,
};
use scribe_pty::graphics_framing::{
    GraphicsStorageBudget, GraphicsStorageClass, GraphicsStorageRejection, GraphicsStorageVec,
    KittyAction, KittyCommand, KittyPlacementMode,
};

/// Result of one ledger-charged canonical mutation.
pub type MutationResult = Result<(), GraphicsStorageRejection>;

/// Ordered, ledger-charged canonical mutations for one transactional phase.
///
/// Grid effects can republish up to every live placement, so the mutation list
/// is hostile-input proportional and reserves each entry before retaining it.
#[derive(Debug)]
pub struct MutationLog {
    entries: GraphicsStorageVec<CanonicalImageMutation>,
}

impl MutationLog {
    /// Allocate one charged log against the session/process ledger pair.
    pub fn new(budget: Arc<GraphicsStorageBudget>) -> Result<Self, GraphicsStorageRejection> {
        let entries = GraphicsStorageVec::new(budget, GraphicsStorageClass::CanonicalMutations)?;
        Ok(Self { entries })
    }

    fn push(&mut self, mutation: CanonicalImageMutation) -> MutationResult {
        self.entries.push(mutation)
    }

    fn reject(&mut self, reason: TerminalImageRejectionReason) -> MutationResult {
        self.push(CanonicalImageMutation::Reject { reason })
    }

    /// Borrow the ordered mutations while their storage ownership lives.
    #[must_use]
    pub fn as_slice(&self) -> &[CanonicalImageMutation] {
        self.entries.as_slice()
    }
}

/// Ordered canonical mutation published to accounting, evidence, and clients.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CanonicalImageMutation {
    /// A definition was created or replaced under the current generation.
    Define { definition: TerminalImageDefinition },
    /// A placement was created, replaced, or moved on exactly one screen.
    Place { screen: TerminalScreenKind, placement: TerminalImagePlacement },
    /// One exact placement identity left canonical state.
    RemovePlacement {
        screen: TerminalScreenKind,
        image_id: TerminalImageId,
        placement_id: TerminalPlacementId,
        reason: PlacementRemoval,
    },
    /// One definition's canonical bytes are no longer referenced.
    FreeImage { image_id: TerminalImageId, evicted: bool },
    /// A protocol-level failure that changed nothing.
    Reject { reason: TerminalImageRejectionReason },
}

/// Why an exact placement identity was removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlacementRemoval {
    /// An explicit Kitty delete command named this placement.
    Deleted,
    /// A terminal erase, scroll, resize, screen, or reset effect dropped it.
    GridEffect,
    /// A session quota forced deterministic eviction.
    Evicted,
}

/// One definition plus the monotonic tick that fixes its eviction order.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CanonicalDefinition {
    definition: TerminalImageDefinition,
    defined_at: u64,
}

/// One placement plus the monotonic tick that fixes its eviction order.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CanonicalPlacement {
    placement: TerminalImagePlacement,
    placed_at: u64,
}

/// Exact protocol identity of one placement, scoped to its owning screen.
type PlacementKey = (TerminalScreenKind, TerminalImageId, TerminalPlacementId);

/// First identifier the server hands an image the application did not name.
///
/// Kitty's `i=` is 32 bits wide, so everything from here up is out of reach of
/// any command an application can send.
const FIRST_ASSIGNED_IMAGE_ID: u64 = 1 << 32;

/// Whether the server chose this identifier because the application named none.
///
/// No supported command can name such an image again: it can be neither placed
/// a second time nor deleted by identifier, so its definition is only worth
/// keeping while a placement still shows it.
#[must_use]
pub const fn is_server_assigned(image_id: TerminalImageId) -> bool {
    image_id.0 >= FIRST_ASSIGNED_IMAGE_ID
}

/// Where a restored canonical state picks its counters back up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanonicalRestoreCursor {
    pub generation: TerminalImageGeneration,
    pub active_screen: TerminalScreenKind,
    /// Next server-assigned identifier, so a handoff does not reissue one.
    pub next_assigned_image_id: u64,
}

/// Terminal facts a mutation needs from the production Alacritty observer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MutationContext {
    pub screen: TerminalScreenKind,
    pub cursor_row: i32,
    pub cursor_column: u16,
    pub cell_width_pixels: u16,
    pub cell_height_pixels: u16,
}

/// Payload-free decoded canonical facts carried by a completed boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedImageMeta {
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
}

/// Canonical, generation-tagged image state for one session.
// @lat: [[terminal-images#Terminal Images#Transactional Image Mutations]]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalImageState {
    limits: ImageLimits,
    generation: TerminalImageGeneration,
    active_screen: TerminalScreenKind,
    definitions: BTreeMap<TerminalImageId, CanonicalDefinition>,
    placements: BTreeMap<PlacementKey, CanonicalPlacement>,
    /// Monotonic tick making eviction order deterministic and independent of
    /// identifier values chosen by a hostile application.
    tick: u64,
    /// Next server-assigned identifier for images the application did not name.
    next_assigned_image_id: u64,
}

impl CanonicalImageState {
    /// Empty state under the session's immutable limits.
    #[must_use]
    pub fn new(limits: ImageLimits) -> Self {
        Self {
            limits,
            generation: TerminalImageGeneration(1),
            active_screen: TerminalScreenKind::Primary,
            definitions: BTreeMap::new(),
            placements: BTreeMap::new(),
            tick: 0,
            // Server-assigned identifiers start above the Kitty `i=` range so
            // they can never collide with an application-chosen identifier.
            next_assigned_image_id: FIRST_ASSIGNED_IMAGE_ID,
        }
    }

    /// Rebuild committed state from a handoff burst's definitions/placements.
    ///
    /// Ordering fixes the eviction ticks, so the successor evicts in the same
    /// order the sender would have. `next_assigned_image_id` travels too: a
    /// successor that restarted it would hand an application-invisible image a
    /// identifier the sender had already issued.
    // @lat: [[terminal-images#Terminal Images#Image State Across Handoff]]
    #[must_use]
    pub fn restore(
        limits: ImageLimits,
        cursor: CanonicalRestoreCursor,
        definitions: &[TerminalImageDefinition],
        placements: &[(TerminalScreenKind, TerminalImagePlacement)],
    ) -> Self {
        let mut state = Self::new(limits);
        state.generation = cursor.generation;
        state.active_screen = cursor.active_screen;
        state.next_assigned_image_id = cursor.next_assigned_image_id;
        for definition in definitions {
            let defined_at = state.next_tick();
            state.definitions.insert(
                definition.id,
                CanonicalDefinition { definition: definition.clone(), defined_at },
            );
        }
        for (screen, placement) in placements {
            let placed_at = state.next_tick();
            state.placements.insert(
                (*screen, placement.image_id, placement.id),
                CanonicalPlacement { placement: placement.clone(), placed_at },
            );
        }
        state
    }

    /// Next server-assigned identifier, so a handoff does not reissue one.
    #[must_use]
    pub const fn next_assigned_image_id(&self) -> u64 {
        self.next_assigned_image_id
    }

    #[must_use]
    pub fn definition_count(&self) -> usize {
        self.definitions.len()
    }

    #[must_use]
    pub fn placement_count(&self) -> usize {
        self.placements.len()
    }

    #[must_use]
    pub fn active_screen(&self) -> TerminalScreenKind {
        self.active_screen
    }

    pub fn set_active_screen(&mut self, screen: TerminalScreenKind) {
        self.active_screen = screen;
    }

    pub fn set_generation(&mut self, generation: TerminalImageGeneration) {
        self.generation = generation;
    }

    /// Generation every definition and placement committed here is tagged with.
    #[must_use]
    pub const fn generation(&self) -> TerminalImageGeneration {
        self.generation
    }

    /// Payload-free canonical definitions in identifier order.
    #[must_use]
    pub fn definitions(&self) -> Vec<TerminalImageDefinition> {
        self.definitions.values().map(|entry| entry.definition.clone()).collect()
    }

    /// Identifiers of every definition canonical state currently holds.
    #[must_use]
    pub fn definition_ids(&self) -> BTreeSet<TerminalImageId> {
        self.definitions.keys().copied().collect()
    }

    /// Payload-free canonical placements in screen/image/placement order.
    #[must_use]
    pub fn placements(&self) -> Vec<(TerminalScreenKind, TerminalImagePlacement)> {
        self.placements.iter().map(|(key, entry)| (key.0, entry.placement.clone())).collect()
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.saturating_add(1);
        self.tick
    }

    /// Apply one completed Kitty boundary and record its ordered mutations.
    pub fn apply_kitty(
        &mut self,
        command: &KittyCommand,
        decoded: Option<DecodedImageMeta>,
        context: MutationContext,
        out: &mut MutationLog,
    ) -> MutationResult {
        match command.action {
            KittyAction::Query => Ok(()),
            KittyAction::Transmit | KittyAction::TransmitDisplay => {
                let Some(decoded) = decoded else { return Ok(()) };
                // A transmit that neither names its image nor displays it can
                // never be shown: nothing could place it later. It was decoded
                // and validated like any other; retaining it would only charge
                // the session for pixels no command can reach.
                if command.image_id.is_none() && command.action == KittyAction::Transmit {
                    return Ok(());
                }
                let image_id =
                    command.image_id.map_or(TerminalImageId(self.next_assigned_image_id), |id| {
                        TerminalImageId(u64::from(id))
                    });
                let Ok(definition) = TerminalImageDefinition::new(
                    image_id,
                    self.generation,
                    decoded.width,
                    decoded.height,
                    decoded.has_alpha,
                ) else {
                    return out.reject(TerminalImageRejectionReason::InvalidDimensions);
                };
                // A compound transmit-and-display validates both halves before
                // either is committed, so a bad placement never leaves a
                // half-applied definition behind.
                let placement = if command.action == KittyAction::TransmitDisplay {
                    match kitty_placement(command, &definition, self.generation, context)
                        .and_then(|placement| validated(placement, &definition))
                    {
                        Ok(placement) => Some(placement),
                        Err(reason) => return out.reject(reason),
                    }
                } else {
                    None
                };
                self.commit_definition(definition, command.image_id.is_none(), out)?;
                placement.map_or(Ok(()), |placement| {
                    self.insert_placement(placement, context.screen, out)
                })
            }
            KittyAction::Put => {
                let Some(image_id) = command.image_id.map(|id| TerminalImageId(u64::from(id)))
                else {
                    return out.reject(TerminalImageRejectionReason::ImageNotFound);
                };
                if !self.definitions.contains_key(&image_id) {
                    return out.reject(TerminalImageRejectionReason::ImageNotFound);
                }
                self.place_kitty(command, image_id, context, out)
            }
            KittyAction::Delete => self.apply_delete(kitty_delete(command), out),
        }
    }

    /// Apply one decoded Sixel image: define it and place it at the cursor.
    pub fn apply_sixel(
        &mut self,
        decoded: DecodedImageMeta,
        context: MutationContext,
        out: &mut MutationLog,
    ) -> MutationResult {
        let image_id = TerminalImageId(self.next_assigned_image_id);
        let Ok(definition) = TerminalImageDefinition::new(
            image_id,
            self.generation,
            decoded.width,
            decoded.height,
            decoded.has_alpha,
        ) else {
            return out.reject(TerminalImageRejectionReason::InvalidDimensions);
        };
        let source = PixelRect { x: 0, y: 0, width: definition.width, height: definition.height };
        let Some(destination) = cell_extent(source.width, source.height, context) else {
            return out.reject(TerminalImageRejectionReason::InvalidDimensions);
        };
        let placement = TerminalImagePlacement {
            id: TerminalPlacementId(0),
            image_id,
            generation: self.generation,
            protocol: TerminalImageProtocol::Sixel,
            kind: TerminalImagePlacementKind::Sixel,
            anchor: TerminalCellAnchor { row: context.cursor_row, column: context.cursor_column },
            source,
            destination,
            pixel_offset_x: 0,
            pixel_offset_y: 0,
            z_index: 0,
            scrolls_with_grid: true,
            move_cursor: true,
            cell_clip: None,
            placeholder: None,
        };
        let placement = match validated(placement, &definition) {
            Ok(placement) => placement,
            Err(reason) => return out.reject(reason),
        };
        self.commit_definition(definition, true, out)?;
        self.insert_placement(placement, context.screen, out)
    }

    /// Commit one validated definition, evicting the oldest images first.
    fn commit_definition(
        &mut self,
        definition: TerminalImageDefinition,
        assigned: bool,
        out: &mut MutationLog,
    ) -> MutationResult {
        let image_id = definition.id;
        if !self.definitions.contains_key(&image_id) {
            self.evict_definitions_for_one_more(out)?;
        }
        if assigned {
            self.next_assigned_image_id = self.next_assigned_image_id.saturating_add(1);
        }
        let defined_at = self.next_tick();
        self.definitions
            .insert(image_id, CanonicalDefinition { definition: definition.clone(), defined_at });
        out.push(CanonicalImageMutation::Define { definition })
    }

    fn place_kitty(
        &mut self,
        command: &KittyCommand,
        image_id: TerminalImageId,
        context: MutationContext,
        out: &mut MutationLog,
    ) -> MutationResult {
        let Some(definition) =
            self.definitions.get(&image_id).map(|entry| entry.definition.clone())
        else {
            return out.reject(TerminalImageRejectionReason::ImageNotFound);
        };
        match kitty_placement(command, &definition, self.generation, context)
            .and_then(|placement| validated(placement, &definition))
        {
            Ok(placement) => self.insert_placement(placement, context.screen, out),
            Err(reason) => out.reject(reason),
        }
    }

    /// Commit one validated placement, evicting the oldest placements first.
    fn insert_placement(
        &mut self,
        placement: TerminalImagePlacement,
        screen: TerminalScreenKind,
        out: &mut MutationLog,
    ) -> MutationResult {
        let key = (screen, placement.image_id, placement.id);
        if !self.placements.contains_key(&key) {
            self.evict_placements_for_one_more(out)?;
        }
        let placed_at = self.next_tick();
        self.placements.insert(key, CanonicalPlacement { placement: placement.clone(), placed_at });
        out.push(CanonicalImageMutation::Place { screen, placement })
    }

    /// Apply one exact protocol delete across its own scope.
    ///
    /// Identity and placement scopes reach both screens, matching Kitty's
    /// image-global delete semantics; every geometric scope stays on the
    /// active screen only.
    pub fn apply_delete(
        &mut self,
        delete: TerminalImageDelete,
        out: &mut MutationLog,
    ) -> MutationResult {
        let both_screens = matches!(
            delete.scope,
            TerminalImageDeleteScope::Image | TerminalImageDeleteScope::Placement
        );
        let active = self.active_screen;
        let doomed: Vec<PlacementKey> = self
            .placements
            .iter()
            .filter(|(key, entry)| {
                (both_screens || key.0 == active) && entry.placement.matches_delete(&delete)
            })
            .map(|(key, _)| *key)
            .collect();
        let mut freed: BTreeSet<TerminalImageId> = BTreeSet::new();
        for key in doomed {
            freed.insert(key.1);
            self.remove_placement(key, PlacementRemoval::Deleted, out)?;
        }
        if !delete.free_image_data {
            return Ok(());
        }
        if delete.scope == TerminalImageDeleteScope::Image {
            freed.extend(delete.image_id);
        }
        let still_placed: BTreeSet<TerminalImageId> =
            self.placements.keys().map(|key| key.1).collect();
        for image_id in freed {
            if still_placed.contains(&image_id) {
                continue;
            }
            if self.definitions.remove(&image_id).is_some() {
                out.push(CanonicalImageMutation::FreeImage { image_id, evicted: false })?;
            }
        }
        Ok(())
    }

    fn remove_placement(
        &mut self,
        key: PlacementKey,
        reason: PlacementRemoval,
        out: &mut MutationLog,
    ) -> MutationResult {
        if self.placements.remove(&key).is_none() {
            return Ok(());
        }
        out.push(CanonicalImageMutation::RemovePlacement {
            screen: key.0,
            image_id: key.1,
            placement_id: key.2,
            reason,
        })?;
        self.free_unreachable_definition(key.1, reason == PlacementRemoval::Evicted, out)
    }

    /// Free a server-assigned definition once no placement shows it.
    ///
    /// Every path that drops a placement funnels through
    /// [`Self::remove_placement`], so this is the one place an image the
    /// application cannot name stops being retained. The definition is removed
    /// before the record is logged, and every other free site only logs a
    /// definition it actually removed, so each image is freed exactly once.
    /// An image the application named is left alone: it can still be placed
    /// again, and only an explicit data-freeing delete, a reset, or a session
    /// ceiling ends it.
    fn free_unreachable_definition(
        &mut self,
        image_id: TerminalImageId,
        evicted: bool,
        out: &mut MutationLog,
    ) -> MutationResult {
        if !is_server_assigned(image_id) || self.is_placed(image_id) {
            return Ok(());
        }
        if self.definitions.remove(&image_id).is_none() {
            return Ok(());
        }
        out.push(CanonicalImageMutation::FreeImage { image_id, evicted })
    }

    /// Whether any placement on either screen still references `image_id`.
    fn is_placed(&self, image_id: TerminalImageId) -> bool {
        [TerminalScreenKind::Primary, TerminalScreenKind::Alternate].into_iter().any(|screen| {
            let first = (screen, image_id, TerminalPlacementId(u64::MIN));
            let last = (screen, image_id, TerminalPlacementId(u64::MAX));
            self.placements.range(first..=last).next().is_some()
        })
    }

    /// Remove every visible placement on one screen (ED2 and 1049 creation).
    pub fn clear_screen(
        &mut self,
        screen: TerminalScreenKind,
        out: &mut MutationLog,
    ) -> MutationResult {
        let doomed: Vec<PlacementKey> =
            self.placements.keys().copied().filter(|key| key.0 == screen).collect();
        for key in doomed {
            self.remove_placement(key, PlacementRemoval::GridEffect, out)?;
        }
        Ok(())
    }

    /// Drop every definition and placement (RIS and equivalent hard resets).
    ///
    /// A reset invalidates the whole scene, so it also opens the next
    /// generation. Callers preflight generation headroom before mutating; an
    /// exhausted counter here can only mean that preflight was skipped.
    pub fn reset(&mut self, out: &mut MutationLog) -> MutationResult {
        let next_generation =
            self.generation.0.checked_add(1).ok_or(GraphicsStorageRejection::InternalInvariant)?;
        let doomed: Vec<PlacementKey> = self.placements.keys().copied().collect();
        for key in doomed {
            self.remove_placement(key, PlacementRemoval::GridEffect, out)?;
        }
        let images: Vec<TerminalImageId> = self.definitions.keys().copied().collect();
        self.definitions.clear();
        for image_id in images {
            out.push(CanonicalImageMutation::FreeImage { image_id, evicted: false })?;
        }
        self.active_screen = TerminalScreenKind::Primary;
        self.generation = TerminalImageGeneration(next_generation);
        Ok(())
    }

    /// Drop Sixel placements overlapping one half-open erase rectangle.
    ///
    /// Kitty graphics are independent of ordinary text erases, so classic and
    /// placeholder placements survive every erase short of ED2 or reset.
    pub fn erase_cells(
        &mut self,
        screen: TerminalScreenKind,
        area: TerminalImageCellClip,
        out: &mut MutationLog,
    ) -> MutationResult {
        let doomed: Vec<PlacementKey> = self
            .placements
            .iter()
            .filter(|(key, entry)| {
                key.0 == screen
                    && entry.placement.kind == TerminalImagePlacementKind::Sixel
                    && entry.placement.intersects_cells(area)
            })
            .map(|(key, _)| *key)
            .collect();
        for key in doomed {
            self.remove_placement(key, PlacementRemoval::GridEffect, out)?;
        }
        Ok(())
    }

    /// Scroll one screen's placements through a half-open margin.
    pub fn scroll(
        &mut self,
        screen: TerminalScreenKind,
        margin: TerminalImageCellClip,
        rows: i32,
        out: &mut MutationLog,
    ) -> MutationResult {
        self.retain_on_screen(screen, out, |placement| placement.apply_scroll(margin, rows))
    }

    /// Clip one screen's placements to a half-open viewport rectangle.
    pub fn clip_to_viewport(
        &mut self,
        screen: TerminalScreenKind,
        viewport: TerminalImageCellClip,
        out: &mut MutationLog,
    ) -> MutationResult {
        self.retain_on_screen(screen, out, |placement| placement.clip_to_viewport(viewport))
    }

    fn retain_on_screen(
        &mut self,
        screen: TerminalScreenKind,
        out: &mut MutationLog,
        mut keep: impl FnMut(&mut TerminalImagePlacement) -> bool,
    ) -> MutationResult {
        let mut doomed: Vec<PlacementKey> = Vec::new();
        let mut moved: Vec<TerminalImagePlacement> = Vec::new();
        for (key, entry) in &mut self.placements {
            if key.0 != screen {
                continue;
            }
            // Only `anchor.row` and `cell_clip` can move under a grid effect,
            // so republication stays limited to placements that really moved.
            let before = (entry.placement.anchor.row, entry.placement.cell_clip);
            if !keep(&mut entry.placement) {
                doomed.push(*key);
                continue;
            }
            if before != (entry.placement.anchor.row, entry.placement.cell_clip) {
                moved.push(entry.placement.clone());
            }
        }
        for placement in moved {
            out.push(CanonicalImageMutation::Place { screen, placement })?;
        }
        for key in doomed {
            self.remove_placement(key, PlacementRemoval::GridEffect, out)?;
        }
        Ok(())
    }

    /// Free the oldest definitions until one more fits the session ceiling.
    fn evict_definitions_for_one_more(&mut self, out: &mut MutationLog) -> MutationResult {
        let ceiling =
            usize::try_from(self.limits.max_images_per_session).unwrap_or(usize::MAX).max(1);
        while self.definitions.len() >= ceiling {
            let Some(image_id) = self.oldest_definition() else { break };
            let doomed: Vec<PlacementKey> =
                self.placements.keys().copied().filter(|key| key.1 == image_id).collect();
            for key in doomed {
                self.remove_placement(key, PlacementRemoval::Evicted, out)?;
            }
            // Removing the last placement of a server-assigned image already
            // freed and logged it, so only a definition still held is logged.
            if self.definitions.remove(&image_id).is_some() {
                out.push(CanonicalImageMutation::FreeImage { image_id, evicted: true })?;
            }
        }
        Ok(())
    }

    /// Free the oldest placements until one more fits the session ceiling.
    fn evict_placements_for_one_more(&mut self, out: &mut MutationLog) -> MutationResult {
        let ceiling =
            usize::try_from(self.limits.max_placements_per_session).unwrap_or(usize::MAX).max(1);
        while self.placements.len() >= ceiling {
            let Some(key) = self.oldest_placement() else { break };
            self.remove_placement(key, PlacementRemoval::Evicted, out)?;
        }
        Ok(())
    }

    fn oldest_definition(&self) -> Option<TerminalImageId> {
        self.definitions
            .iter()
            .min_by_key(|(id, entry)| (entry.defined_at, **id))
            .map(|(id, _)| *id)
    }

    fn oldest_placement(&self) -> Option<PlacementKey> {
        self.placements
            .iter()
            .min_by_key(|(key, entry)| (entry.placed_at, **key))
            .map(|(key, _)| *key)
    }
}

/// Validate one placement's own scalars and its source rectangle against the
/// definition it references.
fn validated(
    placement: TerminalImagePlacement,
    definition: &TerminalImageDefinition,
) -> Result<TerminalImagePlacement, TerminalImageRejectionReason> {
    let within = placement
        .source
        .x
        .checked_add(placement.source.width)
        .is_some_and(|right| right <= definition.width)
        && placement
            .source
            .y
            .checked_add(placement.source.height)
            .is_some_and(|bottom| bottom <= definition.height);
    if placement.validate_scalars().is_err() || !within {
        return Err(TerminalImageRejectionReason::InvalidDimensions);
    }
    Ok(placement)
}

/// Conservative cell extent covering `width` by `height` source pixels.
fn cell_extent(width: u32, height: u32, context: MutationContext) -> Option<CellExtent> {
    let columns = width.div_ceil(u32::from(context.cell_width_pixels.max(1)));
    let rows = height.div_ceil(u32::from(context.cell_height_pixels.max(1)));
    Some(CellExtent {
        columns: u16::try_from(columns).ok().filter(|value| *value > 0)?,
        rows: u16::try_from(rows).ok().filter(|value| *value > 0)?,
    })
}

/// Build one canonical placement from a Kitty display command.
fn kitty_placement(
    command: &KittyCommand,
    definition: &TerminalImageDefinition,
    generation: TerminalImageGeneration,
    context: MutationContext,
) -> Result<TerminalImagePlacement, TerminalImageRejectionReason> {
    let invalid = TerminalImageRejectionReason::InvalidDimensions;
    let x = command.source_x.unwrap_or(0);
    let y = command.source_y.unwrap_or(0);
    // An oversized `w=`/`h=` is a protocol error, not something to clamp.
    let width = command.source_width.unwrap_or_else(|| definition.width.saturating_sub(x));
    let height = command.source_height.unwrap_or_else(|| definition.height.saturating_sub(y));
    if width == 0 || height == 0 {
        return Err(invalid);
    }
    let source = PixelRect { x, y, width, height };
    let derived = cell_extent(width, height, context).ok_or(invalid)?;
    let destination = CellExtent {
        columns: command
            .columns
            .map_or(Ok(derived.columns), |value| u16::try_from(value).map_err(|_| invalid))?,
        rows: command
            .rows
            .map_or(Ok(derived.rows), |value| u16::try_from(value).map_err(|_| invalid))?,
    };
    let placeholder = match command.placement_mode {
        KittyPlacementMode::Classic => None,
        KittyPlacementMode::UnicodePlaceholder => Some(PlaceholderMetadata {
            // Kitty encodes 24 identifier bits in the foreground colour and
            // adds the most significant byte only when the image needs it.
            image_identity_bits: if definition.id.0 > 0x00ff_ffff { 32 } else { 24 },
            placement_id_in_underline: command.placement_id.is_some(),
            background_alpha: 0,
        }),
    };
    let kind = match command.placement_mode {
        KittyPlacementMode::Classic => TerminalImagePlacementKind::KittyClassic,
        KittyPlacementMode::UnicodePlaceholder => {
            TerminalImagePlacementKind::KittyUnicodePlaceholder
        }
    };
    Ok(TerminalImagePlacement {
        id: TerminalPlacementId(u64::from(command.placement_id.unwrap_or(0))),
        image_id: definition.id,
        generation,
        protocol: TerminalImageProtocol::Kitty,
        kind,
        anchor: TerminalCellAnchor { row: context.cursor_row, column: context.cursor_column },
        source,
        destination,
        pixel_offset_x: u16::try_from(command.pixel_x.unwrap_or(0)).map_err(|_| invalid)?,
        pixel_offset_y: u16::try_from(command.pixel_y.unwrap_or(0)).map_err(|_| invalid)?,
        z_index: command.z_index.unwrap_or(0),
        scrolls_with_grid: true,
        // Kitty's `C=1` suppresses cursor movement; `C=0` and an omitted `C`
        // both leave the cursor after a classic image.
        move_cursor: command.placement_mode == KittyPlacementMode::Classic
            && !command.move_cursor.unwrap_or(false),
        cell_clip: None,
        placeholder,
    })
}

/// Translate one Kitty `a=d` command into an exact canonical delete.
///
/// Every operand keeps its own presence: an omitted `i=`, `p=`, `x=`, `y=`, or
/// `z=` stays `None` and matches everything in scope, while an explicit `0`
/// stays a literal value that matches only identity or coordinate zero.
#[must_use]
pub fn kitty_delete(command: &KittyCommand) -> TerminalImageDelete {
    // Kitty defaults `d` to `a` only when the operand is omitted entirely.
    let selector = command.delete.map_or('a', |delete| delete.selector);
    let free_image_data = command.delete.is_some_and(|delete| delete.free_data);
    let scope = match selector.to_ascii_lowercase() {
        'i' if command.placement_id.is_some() => TerminalImageDeleteScope::Placement,
        'i' => TerminalImageDeleteScope::Image,
        'p' => TerminalImageDeleteScope::Cell,
        'x' => TerminalImageDeleteScope::Column,
        'y' => TerminalImageDeleteScope::Row,
        'z' => TerminalImageDeleteScope::ZIndex,
        _ => TerminalImageDeleteScope::AllPlacements,
    };
    // Kitty cell operands are 1-based; canonical anchors are 0-based.
    let cell = |value: Option<u32>| {
        value.map(|value| i32::try_from(value.saturating_sub(1)).unwrap_or(i32::MAX))
    };
    let coordinate = match scope {
        TerminalImageDeleteScope::Cell | TerminalImageDeleteScope::Column => cell(command.source_x),
        TerminalImageDeleteScope::Row => cell(command.source_y),
        TerminalImageDeleteScope::ZIndex => command.z_index,
        _ => None,
    };
    TerminalImageDelete {
        scope,
        image_id: command.image_id.map(|id| TerminalImageId(u64::from(id))),
        placement_id: command.placement_id.map(|id| TerminalPlacementId(u64::from(id))),
        coordinate,
        free_image_data,
    }
}

#[cfg(test)]
mod tests {
    use scribe_image_decode::{DecodeStorage, StorageProcess, StorageValidation};

    use super::*;

    const SCREEN: TerminalImageCellClip =
        TerminalImageCellClip { top: 0, left: 0, bottom: 10, right: 40 };

    fn log() -> MutationLog {
        let budget = DecodeStorage::new(
            StorageProcess::new(u64::MAX),
            u64::MAX,
            0,
            StorageValidation::default(),
        );
        MutationLog::new(budget).expect("an unlimited ledger admits the log")
    }

    fn state(max_images: u32, max_placements: u32) -> CanonicalImageState {
        CanonicalImageState::new(ImageLimits {
            max_images_per_session: max_images,
            max_placements_per_session: max_placements,
            ..ImageLimits::V1
        })
    }

    fn context(screen: TerminalScreenKind, row: i32) -> MutationContext {
        MutationContext {
            screen,
            cursor_row: row,
            cursor_column: 0,
            cell_width_pixels: 8,
            cell_height_pixels: 16,
        }
    }

    /// Place one single-cell Sixel and return the identifier it was assigned.
    fn sixel(state: &mut CanonicalImageState, screen: TerminalScreenKind, row: i32) -> u64 {
        let assigned = state.next_assigned_image_id();
        let decoded = DecodedImageMeta { width: 8, height: 16, has_alpha: false };
        state.apply_sixel(decoded, context(screen, row), &mut log()).expect("sixel commits");
        assigned
    }

    /// Every `FreeImage` a log recorded, in order.
    fn frees(log: &MutationLog) -> Vec<(u64, bool)> {
        log.as_slice()
            .iter()
            .filter_map(|mutation| match mutation {
                CanonicalImageMutation::FreeImage { image_id, evicted } => {
                    Some((image_id.0, *evicted))
                }
                _ => None,
            })
            .collect()
    }

    /// A Sixel has no identifier an application could place again, so the
    /// scroll that carries its only placement away frees the image with it.
    #[test]
    fn a_scrolled_out_sixel_frees_its_definition_exactly_once() {
        let mut state = state(128, 1024);
        let image = sixel(&mut state, TerminalScreenKind::Primary, 0);
        assert!(is_server_assigned(TerminalImageId(image)));

        let mut out = log();
        state.scroll(TerminalScreenKind::Primary, SCREEN, 1, &mut out).expect("scroll commits");

        assert!(matches!(
            out.as_slice(),
            [
                CanonicalImageMutation::RemovePlacement {
                    image_id,
                    reason: PlacementRemoval::GridEffect,
                    ..
                },
                CanonicalImageMutation::FreeImage { image_id: freed, evicted: false },
            ] if image_id.0 == image && freed.0 == image
        ));
        assert_eq!((state.definition_count(), state.placement_count()), (0, 0));
    }

    #[test]
    fn an_erase_and_a_screen_clear_free_only_the_sixels_they_removed() {
        let mut state = state(128, 1024);
        let erased = sixel(&mut state, TerminalScreenKind::Primary, 0);
        let kept = sixel(&mut state, TerminalScreenKind::Primary, 5);
        let alternate = sixel(&mut state, TerminalScreenKind::Alternate, 0);

        let mut erase = log();
        let first_row = TerminalImageCellClip { top: 0, left: 0, bottom: 1, right: 40 };
        state.erase_cells(TerminalScreenKind::Primary, first_row, &mut erase).expect("erase");
        assert_eq!(frees(&erase), [(erased, false)]);

        // Clearing the alternate screen must not reach an image whose only
        // placement lives on the primary screen.
        let mut clear = log();
        state.clear_screen(TerminalScreenKind::Alternate, &mut clear).expect("clear");
        assert_eq!(frees(&clear), [(alternate, false)]);
        assert_eq!(state.definition_ids(), BTreeSet::from([TerminalImageId(kept)]));
    }

    /// The definition ceiling removes the oldest image's placement first; that
    /// removal already frees an assigned image, so the eviction itself must
    /// not log a second record for it.
    #[test]
    fn definition_eviction_logs_one_free_for_an_assigned_image() {
        let mut state = state(2, 1024);
        let oldest = sixel(&mut state, TerminalScreenKind::Primary, 0);
        let _second = sixel(&mut state, TerminalScreenKind::Primary, 1);

        let mut out = log();
        let decoded = DecodedImageMeta { width: 8, height: 16, has_alpha: false };
        state
            .apply_sixel(decoded, context(TerminalScreenKind::Primary, 2), &mut out)
            .expect("the third sixel evicts the first");

        assert_eq!(frees(&out), [(oldest, true)]);
        assert!(matches!(
            out.as_slice().first(),
            Some(CanonicalImageMutation::RemovePlacement { reason: PlacementRemoval::Evicted, .. })
        ));
        assert_eq!((state.definition_count(), state.placement_count()), (2, 2));
    }

    /// An image evicted through the placement ceiling is still an eviction, so
    /// its free record says so.
    #[test]
    fn placement_eviction_frees_an_assigned_image_as_evicted() {
        let mut state = state(128, 1);
        let oldest = sixel(&mut state, TerminalScreenKind::Primary, 0);

        let mut out = log();
        let decoded = DecodedImageMeta { width: 8, height: 16, has_alpha: false };
        state
            .apply_sixel(decoded, context(TerminalScreenKind::Primary, 1), &mut out)
            .expect("the second sixel evicts the first placement");

        assert_eq!(frees(&out), [(oldest, true)]);
        assert_eq!((state.definition_count(), state.placement_count()), (1, 1));
    }

    #[test]
    fn a_reset_frees_each_assigned_image_exactly_once() {
        let mut state = state(128, 1024);
        let first = sixel(&mut state, TerminalScreenKind::Primary, 0);
        let second = sixel(&mut state, TerminalScreenKind::Alternate, 0);

        let mut out = log();
        state.reset(&mut out).expect("reset commits");

        assert_eq!(frees(&out), [(first, false), (second, false)]);
        assert_eq!((state.definition_count(), state.placement_count()), (0, 0));
    }
}
