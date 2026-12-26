//! Command adapter. ID validation is identical to the application's.
use std::sync::Arc;

use api::ApiResult;
use api::port::AgentPort;
use api::port::EndpointSelection;
use api::types::{ChannelId, MessageId, PersonId};
use api::views::{ForwardTo, ImagePart};
use async_trait::async_trait;
use projection::convert::{channel_id, message_id, world_channel, world_message};

use crate::AgentBridge;

/// The same bridge, held by the engine as its port.
pub(super) struct Port(pub(super) Arc<AgentBridge>);

#[async_trait]
impl AgentPort for Port {
    async fn plugin_line(
        &self,
        channel: ChannelId,
        persona: String,
        prompt: String,
        valid: Box<dyn Fn() -> bool + Send + Sync>,
    ) -> ApiResult<String> {
        let agent = self.0.agent().await?;
        if !valid() {
            return Err(api::ApiError::Busy);
        }
        Ok(agent
            .plugin_line(world_channel(&channel)?, persona, prompt)
            .await?)
    }
    async fn send_message(
        &self,
        channel: ChannelId,
        text: String,
        image: Option<ImagePart>,
        reply_to: Option<MessageId>,
    ) -> ApiResult<MessageId> {
        let agent = self.0.agent().await?;
        let ch = world_channel(&channel)?;
        let reply_to = reply_to.as_ref().map(world_message).transpose()?;
        let posted = agent.post_reply(ch, &text, image, reply_to)?;
        let id = message_id(posted.message());
        self.0
            .spawn_in(Some(&channel_id(ch)), "reply", move |a| async move {
                a.respond(posted).await
            })?;
        Ok(id)
    }

    async fn forward(&self, message: MessageId, to: ForwardTo) -> ApiResult<ChannelId> {
        let agent = self.0.agent().await?;
        let id = world_message(&message)?;
        let to = match to {
            ForwardTo::Person { id } => agent::Forward::Person(world::PersonId(id.0)),
            ForwardTo::Host => agent::Forward::Host,
            ForwardTo::Favorites => agent::Forward::Favorites,
        };
        let (ch, posted) = agent.forward(id, &to)?;
        if let Some(posted) = posted {
            self.0
                .spawn_in(Some(&channel_id(ch)), "forward", move |a| async move {
                    a.respond(posted).await
                })?;
        }
        Ok(channel_id(ch))
    }

    async fn rewind(&self, channel: ChannelId, message: MessageId) -> ApiResult<String> {
        let agent = self.0.agent().await?;
        let ch = world_channel(&channel)?;
        let id = world_message(&message)?;
        // Sending again while the reply is still being written: that reply is abandoned
        // first (its message and log entries go with the take-back).
        let rewind = agent.prepare_rewind(ch, id)?;
        self.0.cancel_channel(&channel_id(ch)).await;
        Ok(rewind()?)
    }

    async fn delete_message(&self, channel: ChannelId, message: MessageId) -> ApiResult<()> {
        let agent = self.0.agent().await?;
        let ch = world_channel(&channel)?;
        let id = world_message(&message)?;
        Ok(agent.delete_message(ch, id)?)
    }

    async fn regenerate(&self, channel: ChannelId, message: MessageId) -> ApiResult<()> {
        let agent = self.0.agent().await?;
        let ch = world_channel(&channel)?;
        let id = world_message(&message)?;
        let started = agent.begin_regenerate(ch, id)?;
        self.0
            .spawn_in(Some(&channel_id(ch)), "regenerate", move |a| async move {
                a.finish_regenerate(started).await
            })
    }

    async fn wrapup(&self, channel: ChannelId) -> ApiResult<()> {
        let ch = world_channel(&channel)?;
        self.0
            .spawn("wrap-up", move |a| async move { a.wrapup(ch).await })
    }

    async fn presence(&self, opened: bool) -> ApiResult<()> {
        self.0.spawn("presence", move |a| async move {
            a.presence(opened).await.map(drop)
        })
    }

    async fn on_event(&self) -> ApiResult<()> {
        self.0.spawn(
            "event seeds",
            |a| async move { a.on_event().await.map(drop) },
        )
    }

    async fn on_rename(&self) -> ApiResult<()> {
        self.0
            .spawn("rename", |a| async move { a.on_rename().await })
    }

    async fn end_away(&self) -> ApiResult<()> {
        self.0.agent().await?.end_away(false)?;
        Ok(())
    }

    async fn group_opened(
        &self,
        channel: ChannelId,
        by: Option<PersonId>,
        purpose: String,
    ) -> ApiResult<()> {
        let agent = self.0.agent().await?;
        let ch = world_channel(&channel)?;
        let by = by.map(|p| world::PersonId(p.0));
        Ok(agent.group_opening(ch, by.as_ref(), &purpose)?)
    }

    async fn found_opened(
        &self,
        channel: ChannelId,
        by: Option<PersonId>,
        topic: String,
    ) -> ApiResult<()> {
        let agent = self.0.agent().await?;
        let ch = world_channel(&channel)?;
        let by = by.map(|p| world::PersonId(p.0));
        Ok(agent.found_opening(ch, by.as_ref(), &topic).await?)
    }

    async fn members_changed(
        &self,
        channel: ChannelId,
        joined: Vec<PersonId>,
        left: Vec<PersonId>,
    ) -> ApiResult<()> {
        let agent = self.0.agent().await?;
        let ch = world_channel(&channel)?;
        let ids = |v: Vec<PersonId>| -> Vec<world::PersonId> {
            v.into_iter().map(|p| world::PersonId(p.0)).collect()
        };
        Ok(agent.members_changed(ch, &ids(joined), &ids(left)).await?)
    }

    async fn group_changed(
        &self,
        channel: ChannelId,
        what: api::port::GroupChange,
    ) -> ApiResult<()> {
        let agent = self.0.agent().await?;
        let ch = world_channel(&channel)?;
        Ok(agent.group_changed(ch, what).await?)
    }

    fn set_endpoints(&self, endpoints: EndpointSelection) -> ApiResult<()> {
        endpoints
            .config()
            .validate()
            .map_err(|_| api::ApiError::Invalid {
                field: "profile".into(),
            })?;
        let mut state = self.0.state();
        if let Some(agent) = &state.agent {
            agent.set_endpoints(endpoints.clone())?;
        }
        state.endpoints = endpoints;
        Ok(())
    }

    fn idle(&self) -> bool {
        let Ok(_building) = self.0.building.try_lock() else {
            return false;
        };
        let state = self.0.state();
        state.idle() && self.0.tasks.empty()
    }

    fn pause(&self) -> ApiResult<api::port::AgentPause> {
        let _building = self
            .0
            .building
            .try_lock()
            .map_err(|_| api::ApiError::Busy)?;
        let mut state = self.0.state();
        if !state.idle() || !self.0.tasks.empty() {
            return Err(api::ApiError::Busy);
        }
        state.paused = true;
        let bridge = self.0.clone();
        Ok(api::port::AgentPause::new(move || {
            bridge.state().paused = false
        }))
    }

    fn switch_world(&self, path: &std::path::Path, key: Option<&str>) {
        self.0.state().select(path, key);
    }
}
