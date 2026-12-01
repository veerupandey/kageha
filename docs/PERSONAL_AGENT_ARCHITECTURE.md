# Kageha Personal architecture

Kageha Personal brings the Kageha agent to the owner's messaging channels. A Personal gateway handles the conversation and delivery. A dedicated Kageha instance supplies the models, tools, workspaces, and approval controls. [Kageha Rust architecture](ARCHITECTURE.md) · [Personal setup](../integrations/personal/README.md)

## System overview

```mermaid
flowchart TB
    accTitle: Inside Kageha Personal
    accDescr: Paired channels or the hosted hub reach the Personal gateway. The gateway tracks messages in its journal and uses the owner's Kageha runtime for agent work.
    Channels["Paired channels<br/>iMessage · WhatsApp<br/>SMS · voice"]
    Hub["Hosted beta hub<br/>iMessage · owner desk"]
    Gateway["Personal gateway<br/>Task routing · approvals · delivery"]
    Runtime["Owner's Kageha runtime<br/>Sessions · tools · artifacts"]
    Journal["Task journal<br/>SQLite · reminders · outbox"]

    Channels <--> Gateway
    Hub <--> Gateway
    Gateway <--> Runtime
    Gateway --- Journal

    classDef personal fill:#f2eaff,stroke:#7850ad,color:#362153,stroke-width:2px
    classDef runtime fill:#172b4d,stroke:#557cbd,color:#ffffff,stroke-width:2px
    class Gateway personal
    class Runtime runtime
```

1. **Receive and route.** The gateway records the incoming message and looks up the relevant work from the thread, reply, or task reference. A reminder or scheduled job can also trigger work. [Gateway and journal](../integrations/personal/assistant.mjs)
2. **Work in the owner's instance.** Requests that need the agent use the normal Rust session API. The runtime handles models, browsing, tools, and action approvals. The gateway can relay progress or a decision to the owner and use the same session to continue the work. [Turn integration](../integrations/personal/runtime.mjs)
3. **Deliver the result.** The gateway queues replies and files from the originating task. It records provider acceptance and delivery confirmations as they arrive. The owner can follow up or ask for previously saved files. [Approvals and follow-ups](../integrations/personal/README.md#approvals-and-follow-ups) · [Agents and results](../integrations/personal/README.md#agents-and-results-on-messaging-channels)

## Deployment options

| Deployment | How it works |
| --- | --- |
| **Self-hosted, single owner** | Run the gateway and a dedicated Kageha instance with their own state and credentials. Pair iMessage through a signed-in Mac, use a linked WhatsApp device, or configure a carrier for WhatsApp, SMS, and voice. [Pair messaging and voice](../integrations/personal/README.md#pair-messaging-and-voice) |
| **Hosted invite beta** | The Rust Personal hub handles onboarding, the owner desk, and hosted iMessage routing. Each invitee has a dedicated private Kageha instance and gateway. [Hosted setup](../crates/kageha-personal/README.md) |

A single-owner gateway can also be configured to route selected agents or new messaging conversations to another Kageha backend. Follow-ups, approvals, and artifacts stay with the backend that owns the work. [Backend routing](../integrations/personal/README.md#agents-and-results-on-messaging-channels)

## Gmail commands

A paired Gmail inbox can also start work in the workspace that owns the mailbox. That backend verifies requests against the owner’s Sent folder, persists schedules, and delivers replies and files in the original thread. A linked Personal gateway can deliver a requested result through iMessage or WhatsApp. [Gmail setup](../integrations/personal/README.md#email-commands)
