//! Cold-start conversation hydration and per-conversation head hydration.

use std::{collections::HashSet, sync::Arc};

use anyhow::{Context, Error, Result, bail};
use autosurgeon::Hydrate;
use dioxus::logger::tracing::warn;
use tokio::try_join;
use veilid_core::{KeyPair, RecordKey, SharedSecret};

use crate::{
    chat::{
        conv_keys::{unwrap_conversation_key, verify_roster_binding},
        conversation,
        feed::{
            FeedMessage, MessagePage, ParticipantFeedMeta, message_dedup_key,
            normalize_remote_messages, union_messages_in_place,
        },
        manifest::{ConversationKeyRing, ConversationManifest, ConversationRoster, MemberStatus},
        storage::{self, LocalConversation},
    },
    config,
    helpers::{async_utils::retry_once_on_transient, spawn_blocking},
    session::epoch::{self as session, SessionGuard},
    storage::{
        automerge::{from_automerge, from_automerge_or_rescue},
        background_errors::report_nonfatal,
    },
    user::ctx::UserCtx,
    veilid::store,
};

use super::{
    archive_backfill::{load_archive_messages, merge_loaded_archive_messages},
    member_feed_subkey, member_page_subkey,
};

/// Decodes one automerge-encoded value from `raw`, rescuing corrupt docs and
/// reporting the failure as non-fatal (the caller then skips that slot).
///
/// The single decode wrapper for every watcher/hydration/backfill path; the
/// error policy is fixed here — `report_nonfatal` with `component`/`label` —
/// so callers can never drift into silently swallowing or double-reporting a
/// corrupt doc.
pub(in crate::chat) fn decode_automerge<T: Hydrate>(
    raw: Option<&[u8]>,
    component: &'static str,
    label: &'static str,
    context: &str,
) -> Option<T> {
    raw.and_then(|raw| {
        from_automerge_or_rescue::<T>(raw)
            .map(|(value, _rescued_doc)| value)
            .inspect_err(|e| report_nonfatal(component, label, format!("{context}: {e}")))
            .ok()
    })
}

/// Decodes messages from a single raw page without sorting; callers sort once at the end.
pub(in crate::chat::record) fn decode_page_messages(raw: &[u8]) -> Result<Vec<FeedMessage>> {
    let (page, _rescued_doc) =
        from_automerge_or_rescue::<MessagePage>(raw).context("Corrupt message page")?;
    Ok(page.messages)
}

struct LoadedConversationHeadState {
    key_ring: ConversationKeyRing,
    secret: SharedSecret,
    manifest: ConversationManifest,
    roster: ConversationRoster,
    head_messages: Vec<FeedMessage>,
    feed_metas: Vec<Option<ParticipantFeedMeta>>,
    member_index: usize,
}

pub struct HeadHydration {
    pub conv: Arc<LocalConversation>,
    pub member_index: usize,
    pub feed_metas: Vec<Option<ParticipantFeedMeta>>,
}

async fn load_member_head_state(
    key: &RecordKey,
    secret: &SharedSecret,
    roster: &ConversationRoster,
    manifest_key_str: &str,
) -> Result<(Vec<FeedMessage>, Vec<Option<ParticipantFeedMeta>>)> {
    use futures_util::stream::{self, StreamExt};

    // F5: at most 4 member fetches in flight (each holds a page's bytes), and
    // each member's page is decoded and merged as its slot completes rather
    // than after every member's bytes have landed. `buffered` yields in
    // roster order, so a failed member leaves its own `None` slot and can
    // never shift another member's meta onto the wrong username.
    const MEMBER_HEAD_BUDGET: usize = 4;
    let mut stream = stream::iter(0..roster.members.len())
        .map(|member_index| {
            let key = key.clone();
            let secret = secret.clone();
            let member = roster.members[member_index].clone();
            let manifest_key_str = manifest_key_str.to_owned();
            async move {
                let load_key = key.clone();
                let load_secret = secret.clone();
                let load = move || {
                    let key = load_key.clone();
                    let secret = load_secret.clone();
                    async move {
                        try_join!(
                            store::load_structured(
                                &key,
                                member_page_subkey(member_index),
                                &secret,
                                true
                            ),
                            store::load_structured(
                                &key,
                                member_feed_subkey(member_index),
                                &secret,
                                true
                            ),
                        )
                    }
                };
                match retry_once_on_transient(store::is_transient_network_error, load).await {
                    Err(error) => {
                        report_nonfatal(
                            "chat.record",
                            "Failed to load a member's head subkeys",
                            format!("{manifest_key_str}:{member_index}: {error}"),
                        );
                        Ok((Vec::new(), None))
                    }
                    Ok((page, feed_meta_raw)) => {
                        spawn_blocking(move || {
                            let feed_meta: Option<ParticipantFeedMeta> = decode_automerge(
                                feed_meta_raw.as_deref(),
                                "chat.record",
                                "Corrupt participant feed meta (skipped)",
                                &format!("{manifest_key_str}:{member_index}"),
                            );
                            let mut member_messages = Vec::new();
                            if member.status == MemberStatus::Active
                                && let Some(raw) = page.as_deref()
                            {
                                member_messages = decode_page_messages(raw)?;
                                normalize_remote_messages(&mut member_messages, &member.username);
                            }
                            Ok::<_, Error>((member_messages, feed_meta))
                        })
                        .await?
                    }
                }
            }
        })
        .buffered(MEMBER_HEAD_BUDGET);
    let mut messages = Vec::new();
    let mut feed_metas = Vec::with_capacity(roster.members.len());
    while let Some(result) = stream.next().await {
        let (member_messages, feed_meta) = result?;
        messages.extend(member_messages);
        feed_metas.push(feed_meta);
    }
    Ok((messages, feed_metas))
}

async fn load_conversation_head_state(
    manifest_key: &RecordKey,
    manifest_key_str: &str,
    my_identity_key: &str,
    keypair: &KeyPair,
    guard: &session::SessionGuard,
) -> Result<LoadedConversationHeadState> {
    let (key_ring, secret, manifest, roster, head_messages, feed_metas) =
        store::with_record(manifest_key, None::<&KeyPair>, |key| async move {
            let key_ring_bytes = store::load_unencrypted(&key, ConversationKeyRing::SUBKEY, true)
                .await?
                .context("Key ring subkey empty")?;
            let key_ring: ConversationKeyRing =
                spawn_blocking(move || from_automerge(&key_ring_bytes)).await??;
            let entry = key_ring
                .find_entry(my_identity_key)
                .context("Not in key ring")?;
            let secret = unwrap_conversation_key(&entry.wrapped_key, keypair).await?;
            let (manifest_bytes, roster_bytes) = try_join!(
                store::load_structured(&key, ConversationManifest::SUBKEY, &secret, true),
                store::load_structured(&key, ConversationRoster::SUBKEY, &secret, true),
            )?;
            let manifest_bytes = manifest_bytes.context("Manifest subkey empty")?;
            let roster_bytes = roster_bytes.context("Roster subkey empty")?;
            let (manifest, roster) = spawn_blocking(move || {
                let manifest: ConversationManifest = from_automerge(&manifest_bytes)?;
                let roster: ConversationRoster = from_automerge(&roster_bytes)?;
                Ok::<_, Error>((manifest, roster))
            })
            .await??;
            let (head_messages, feed_metas) =
                load_member_head_state(&key, &secret, &roster, manifest_key_str).await?;
            Ok((
                key_ring,
                secret,
                manifest,
                roster,
                head_messages,
                feed_metas,
            ))
        })
        .await?;

    // Must run outside the record scope above: it opens the record again to
    // read the schema, and scopes on one key must not nest.
    verify_roster_binding(manifest_key, &roster)
        .await
        .with_context(|| format!("Unverified conversation roster for {manifest_key_str}"))?;

    if !guard.is_current() {
        bail!("session changed during conversation hydration");
    }

    let member_index = roster
        .my_member_index(my_identity_key, false)
        .context("Current user not present in conversation roster")?;

    Ok(LoadedConversationHeadState {
        key_ring,
        secret,
        manifest,
        roster,
        head_messages,
        feed_metas,
        member_index,
    })
}

fn apply_head_hydration(
    conv: &mut LocalConversation,
    loaded: LoadedConversationHeadState,
    manifest_key_str: &str,
) -> (usize, Vec<Option<ParticipantFeedMeta>>) {
    let LoadedConversationHeadState {
        key_ring,
        secret,
        manifest,
        roster,
        head_messages,
        feed_metas,
        member_index,
    } = loaded;

    if config::e2e::enabled() {
        // Emit per message this hydration newly inserts from a peer's head page.
        let my_username = roster
            .members
            .get(member_index)
            .map(|member| member.username.as_ref());
        let seen: HashSet<u128> = conv.messages.iter().map(message_dedup_key).collect();
        for message in &head_messages {
            if Some(message.sender_username.as_ref()) != my_username
                && !seen.contains(&message_dedup_key(message))
            {
                config::e2e::event!("message_received", conversation = %manifest_key_str, msg_id = %message.msg_id, from = %message.sender_username);
            }
        }
    }

    conv.manifest = manifest;
    conv.roster = roster;
    conv.key_ring = key_ring;
    conv.set_conv_key(&secret);
    union_messages_in_place(&mut conv.messages, head_messages);
    if let Some(feed_meta) = feed_metas.get(member_index).cloned().flatten() {
        conv.my_feed_meta.merge_from(feed_meta);
    } else {
        warn!(
            "Missing self feed meta during hydration for conversation {manifest_key_str}; keeping local/default state"
        );
    }

    (member_index, feed_metas)
}

/// How much of a conversation [`hydrate_conversation`] pulls from DHT.
///
/// `HeadsOnly` stops after the member head pages (the caller spawns archive
/// backfill itself, e.g. cold-open and invite-accept, so the conversation is
/// usable while history loads). `Full` also loads and merges the archive
/// chain inline (pairing bulk hydration and catch-up discovery).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HydrationScope {
    HeadsOnly,
    Full,
}

/// The single conversation-hydration entry point for every path: cold-open,
/// invite-accept, pairing bulk hydration, catch-up discovery of indexed but
/// locally-unknown conversations, and watcher re-discovery of a conversation
/// whose local state has no key yet.
///
/// Heads are always persisted before any archive work, so watcher/signal
/// paths can authenticate the conversation while archive loads are in flight.
pub async fn hydrate_conversation(
    ctx: &UserCtx,
    manifest_key: &RecordKey,
    manifest_key_str: &str,
    scope: HydrationScope,
    guard: SessionGuard,
) -> Result<HeadHydration> {
    let hydrated = hydrate_conversation_heads(manifest_key, manifest_key_str, ctx, guard).await?;
    if scope == HydrationScope::HeadsOnly {
        return Ok(hydrated);
    }
    if !guard.is_current() {
        bail!("session changed during conversation hydration");
    }
    let archive_messages = load_archive_messages(
        manifest_key_str,
        &hydrated.conv.roster,
        &hydrated.feed_metas,
        &hydrated.conv.conv_secret(),
        &guard,
    )
    .await?;
    if !guard.is_current() {
        bail!("session changed during conversation hydration");
    }
    let conv = if archive_messages.is_empty() {
        hydrated.conv.clone()
    } else {
        merge_loaded_archive_messages(ctx, manifest_key_str, archive_messages, guard).await?;
        storage::load_for_account(&ctx.account_id, manifest_key_str).await?
    };
    if let Some(last_msg) = conv.messages.last()
        && let Err(error) = conversation::update_conversation_preview_for_account(
            ctx,
            manifest_key_str,
            &last_msg.content,
            last_msg.timestamp,
            None,
        )
        .await
    {
        report_nonfatal(
            "chat.record",
            "Failed to update conversation preview after hydration",
            error,
        );
    }
    Ok(HeadHydration {
        conv,
        member_index: hydrated.member_index,
        feed_metas: hydrated.feed_metas,
    })
}

async fn hydrate_conversation_heads(
    manifest_key: &RecordKey,
    manifest_key_str: &str,
    ctx: &UserCtx,
    guard: session::SessionGuard,
) -> Result<HeadHydration> {
    let keypair_owned = ctx.keypair();
    let keypair = keypair_owned
        .as_ref()
        .context("No keypair for conversation hydration")?;
    let loaded = load_conversation_head_state(
        manifest_key,
        manifest_key_str,
        &ctx.dht_key,
        keypair,
        &guard,
    )
    .await?;

    if !guard.is_current() {
        bail!("session changed during conversation hydration");
    }
    let Some(_user_lock) = ctx.lock_for_account_commit(guard).await? else {
        bail!("session changed or account was deleted during conversation hydration");
    };

    let mut hydrated_meta: Option<(usize, Vec<Option<ParticipantFeedMeta>>)> = None;
    storage::mutate_for_account(&ctx.account_id, manifest_key_str, |conv| {
        if !guard.is_current() {
            return false;
        }
        hydrated_meta = Some(apply_head_hydration(conv, loaded, manifest_key_str));
        true
    })
    .await?;

    let (member_index, feed_metas) =
        hydrated_meta.context("session changed during conversation hydration")?;

    if !guard.is_current() {
        bail!("session changed during conversation hydration");
    }

    let conv = storage::load_for_account(&ctx.account_id, manifest_key_str).await?;

    Ok(HeadHydration {
        conv,
        member_index,
        feed_metas,
    })
}
