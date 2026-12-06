# Typic

*Architecture and development plan for a lightweight, extensible AI agent harness*

## Overview

**Typic** is a lightweight, high-performance, open-protocol AI agent harness written in Rust. It is designed to operate efficiently across a wide range of computing environments, particularly systems where CPU time, memory, storage, and other resources must be reserved primarily for the actual workload rather than the software coordinating it.

Typic should be equally at home on low-specification VPS instances, older computers, low-power single-board computers, conventional workstations, and high-performance computing infrastructure.

The project should prioritize low resource consumption, responsiveness, modularity, reliability, portability, and interoperability without sacrificing the capabilities expected from a modern AI agent harness.

Typic is not intended to be a monolithic AI application. Its central component is an independent service responsible for running and managing AI agents. User interfaces, automation systems, and third-party applications communicate with this service through an openly documented protocol.

The official terminal interface, a potential browser interface, and any external clients should all operate through the same public interface.

The project should support numerous AI providers, tool execution, skills, Model Context Protocol (MCP) integrations, persistent sessions, and extensible agent behavior.

**This plan deliberately does not prescribe implementation specifications, performance numbers, library choices, protocol formats, or fixed development stages.** Those decisions should remain with the developer, guided by the project's objectives and technical requirements.

## Core philosophy

Typic should be developed around the principle that an AI agent harness exists to facilitate useful work, not to compete with that work for system resources.

The architecture should emphasize efficiency by design rather than relying on optimization after implementation.

Several principles should guide development:

- **Minimal overhead:** Avoid unnecessary resource consumption during both idle and active operation.
- **Independence:** The agent service must function without requiring a particular user interface.
- **Modularity:** Components should remain independently maintainable and replaceable wherever practical.
- **Interoperability:** External applications should be able to interact with Typic through an open, documented protocol.
- **Portability:** Avoid unnecessary assumptions about operating systems, hardware capabilities, and execution environments.
- **Extensibility:** New providers, tools, skills, and integrations should be straightforward to introduce.
- **Reliability:** Sessions, tool execution, and communication should behave predictably under failures, interruptions, and resource constraints.
- **Transparency:** Users and developers should be able to understand what agents are doing, which tools they are using, and how resources are being consumed.
- **Security:** The system should enforce appropriate boundaries between agent-generated actions, host resources, credentials, and connected clients.

These principles should inform architectural decisions without becoming arbitrary restrictions on how the developer implements them.

## System architecture

Typic should follow a service-oriented architecture centered around a standalone agent runtime.

The service should manage agent execution, provider communication, tool invocation, context, sessions, and integrations.

Clients should communicate with the service rather than directly controlling internal runtime components.

The architecture should distinguish between the following responsibilities.

### Core agent runtime

The runtime is responsible for executing AI agent workflows.

It should manage interactions with language models, interpret model responses, coordinate tool calls, process their results, and determine when an agent operation is complete.

The runtime should support iterative execution in which a model can request actions, receive observations, and continue working.

It should also account for interrupted operations, errors, cancellations, timeouts, and situations in which a model or tool produces unexpected output.

The runtime should avoid coupling its execution logic to a particular model provider or client interface.

### Independent service

The main Typic service should operate independently of any user interface.

Its responsibilities should include managing agent sessions, coordinating active work, exposing the public protocol, maintaining necessary runtime state, and controlling access to system capabilities.

Clients should be able to connect and disconnect without automatically terminating the service or its active sessions.

The service should support multiple sessions and provide a consistent mechanism for clients to inspect and interact with them.

The developer should determine appropriate approaches to concurrency, lifecycle management, state persistence, and resource allocation.

### Open communication protocol

Typic should have its own openly documented protocol that allows independent clients to communicate with the service.

The protocol should expose the functionality necessary to create, inspect, control, and interact with agent sessions.

It should support exchanging messages, receiving streamed output, observing tool activity, handling permissions, reporting errors, and managing session state.

The protocol should consider reconnecting clients, interrupted communication, compatibility between versions, and situations in which multiple clients interact with the same session.

Transport mechanisms and message representations should be selected by the developer according to portability, performance, implementation complexity, and interoperability.

The protocol should not unnecessarily expose internal Rust implementation details.

Third-party clients should have access to the same documented capabilities as official Typic clients, subject to appropriate authorization.

### Official terminal interface

Typic should include its own terminal user interface.

The TUI should be a separate component that communicates with the main service through the public protocol.

It should provide an efficient, keyboard-friendly way to interact with agents, manage sessions, inspect tool activity, configure providers, and review execution output.

The interface should remain responsive in constrained terminal environments, including remote SSH sessions and systems with limited computing resources.

Visual complexity should not be prioritized over usability, clarity, and responsiveness.

The TUI should not be required for the main service to operate.

### Browser and third-party interfaces

Typic should be designed so that browser-based interfaces and third-party applications can connect to the same service.

A browser interface may provide graphical session management, configuration, activity inspection, and interactive conversations.

External clients might include desktop applications, mobile applications, editor integrations, automation tools, or custom interfaces.

The service should not depend on any of these clients being installed or running.

The protocol should make independent client development practical without requiring access to private runtime APIs.

## AI provider ecosystem

Typic should support a broad selection of AI providers from the beginning.

The provider system should make it easy to configure, authenticate, select, and switch between providers and models.

It should accommodate cloud-hosted APIs, local inference systems, compatible API gateways, and other supported inference backends.

Provider integration should account for differences in authentication, request formats, response formats, streaming behavior, tool calling, context limitations, and model capabilities.

A shared abstraction should simplify provider integration without discarding important provider-specific functionality.

The system should allow models to be selected independently of the rest of the agent runtime.

Where appropriate, Typic should support different models for different sessions or tasks.

Provider configuration should be manageable through clients and other supported configuration mechanisms.

Credentials and sensitive provider information should be handled securely.

The developer should determine which providers receive native implementations, which can share compatibility layers, and how provider capabilities are represented.

## Agent execution and tool system

Typic should provide an extensible mechanism through which agents can interact with their environment.

Tools may include filesystem operations, command execution, code manipulation, information retrieval, external services, and other capabilities.

The tool system should distinguish between discovering available tools, describing their capabilities to models, validating requests, executing operations, and returning results.

Tool execution should be observable and controllable.

The system should account for long-running operations, failures, cancellations, unexpected output, and tools that consume substantial resources.

Permissions should be enforced by the runtime rather than relying exclusively on model instructions.

The developer should determine how tools are registered, executed, isolated, and exposed to agents.

Built-in functionality should remain efficient, while external integrations should not impose unnecessary overhead when unused.

## Skills support

Typic should support reusable agent skills.

Skills should allow developers and users to package instructions, workflows, knowledge, and supporting resources that influence how an agent performs particular tasks.

The skill system should support discovery, loading, activation, and management of installed skills.

Skills should be usable without requiring every skill's complete contents to remain permanently loaded into the model context.

The system should consider skill metadata, dependencies, resource references, conflicts, and compatibility.

Skill support should aim for interoperability with established conventions where practical, while allowing Typic-specific capabilities when necessary.

Skills should not automatically receive unrestricted access to host resources simply because they are installed.

The developer should decide the internal representation, discovery strategy, and activation mechanisms.

## Model Context Protocol integration

Typic should support MCP as an integration mechanism for external tools and services.

It should be able to connect to compatible MCP servers, discover their capabilities, invoke supported operations, and handle returned results.

The integration should account for server lifecycle management, connection failures, transport differences, authentication, permissions, and resource consumption.

MCP servers should not need to remain active when they are not required, unless their operation specifically depends on persistent execution.

The system should distinguish between capabilities provided directly by Typic and those exposed through external MCP servers.

MCP integration should remain modular so that changes in MCP functionality do not require unnecessary changes to the core agent runtime.

The developer should determine how much of the MCP ecosystem to expose and how its capabilities map into Typic's agent execution model.

## Context and memory management

Typic should manage the information supplied to models during agent execution.

This includes conversation history, system instructions, tool descriptions, tool results, skill instructions, and other relevant context.

Context management should account for model limitations, memory usage, and the cost of transmitting unnecessary information.

The system should be able to retain useful information while avoiding uncontrolled growth of active context.

Persistent memory, session history, summarization, compaction, and retrieval may be incorporated where appropriate.

The architecture should distinguish between temporary execution context, persistent session state, and information intended to survive across sessions.

The developer should determine which storage and context-management strategies best satisfy Typic's efficiency and reliability goals.

## Sessions and persistence

Sessions should represent independent agent interactions or ongoing workloads.

Typic should support creating, resuming, inspecting, and terminating sessions.

Session management should account for clients disconnecting, the service restarting, operations failing, and multiple clients attempting to interact with the same session.

Persistent state should preserve information necessary for supported recovery and continuation behavior.

The system should avoid unnecessary disk activity and should not assume that every deployment has abundant or fast persistent storage.

Storage implementations should remain appropriately separated from agent execution logic.

The developer should determine persistence guarantees, recovery behavior, storage formats, and concurrency policies.

## Resource efficiency

Resource efficiency is a defining requirement of Typic.

The system should be designed to minimize idle CPU usage, memory consumption, unnecessary I/O, background activity, and startup overhead.

This is particularly important on low-specification machines and systems where the harness must coexist with demanding workloads.

Resource consumption should remain predictable as sessions, integrations, and clients are added.

The architecture should consider lazy initialization, bounded queues, controlled concurrency, efficient streaming, selective loading, and avoiding unnecessary data duplication.

External processes and integrations should be treated as part of the overall resource footprint rather than ignored when evaluating efficiency.

The developer should establish suitable benchmarks and performance targets based on the hardware environments being supported.

No universal memory, startup-time, binary-size, or CPU-usage limits are imposed by this plan.

Performance decisions should be based on measurement and realistic deployment conditions rather than arbitrary numerical targets.

## Hardware and platform compatibility

Typic should be developed with diverse hardware environments in mind.

These include resource-constrained virtual machines, older personal computers, ARM-based single-board computers, conventional servers, and high-performance computing environments.

The project should avoid unnecessary reliance on modern hardware features or large supporting software stacks.

Different operating systems, processor architectures, storage characteristics, and network conditions should be considered.

HPC environments may introduce additional constraints, including restricted networking, shared filesystems, batch scheduling, limited process permissions, and strict resource allocations.

Typic should not assume that it can freely install services, launch unlimited processes, or maintain unrestricted network connections.

The developer should determine supported platforms and compatibility requirements based on practical testing and maintenance capacity.

## Security and permissions

Typic should treat model-generated actions as untrusted until they have been validated and authorized.

The system should provide mechanisms for controlling access to files, processes, commands, external services, credentials, and other sensitive capabilities.

Permissions should be enforced consistently regardless of which client initiates an operation.

Clients should be authenticated and authorized where necessary, particularly when the service is accessible remotely.

The system should consider the risks associated with malicious tool output, prompt injection, untrusted skills, compromised integrations, and unexpected model behavior.

Tool isolation and execution boundaries should be designed according to the capabilities and constraints of the host environment.

Security mechanisms should remain practical for lightweight deployments without sacrificing essential protections.

## Observability and diagnostics

Typic should make agent behavior understandable without requiring expensive monitoring infrastructure.

Users and developers should be able to inspect session activity, model interactions, tool execution, errors, and relevant resource usage.

Diagnostic information should help identify failures, performance bottlenecks, provider issues, and unexpected agent behavior.

Logging and monitoring should be configurable so that deployments can avoid unnecessary overhead.

Sensitive information should not be exposed through diagnostics without appropriate safeguards.

The developer should decide which diagnostic facilities belong in the core service and which should be provided through optional integrations.

## Configuration and extensibility

Typic should be straightforward to configure across both interactive and automated environments.

Configuration should cover providers, models, credentials, tools, skills, MCP integrations, service behavior, permissions, and other relevant settings.

The configuration system should support reproducible deployments without requiring an interactive interface.

Extensibility should be encouraged through documented interfaces and clear component boundaries.

Adding a provider, tool, skill, or client should not require unnecessary modifications to unrelated subsystems.

The developer should determine which extension mechanisms are appropriate and whether any require dynamic loading, external processes, or compile-time integration.

## Reliability and failure handling

Typic should behave predictably when external systems fail.

Potential failures include provider outages, malformed responses, interrupted network connections, unavailable tools, crashed MCP servers, exhausted resources, and unexpected service termination.

The runtime should maintain consistent state and avoid allowing failures in one component to unnecessarily affect unrelated sessions.

Cancellation and cleanup behavior should be clearly defined.

Operations should not silently continue after the user or controlling system reasonably expects them to have stopped.

Recovery behavior should be designed around the guarantees the system can actually provide.

The developer should determine retry policies, fault isolation, recovery mechanisms, and persistence guarantees.

## Testing and validation

Typic should be evaluated for correctness, interoperability, resource efficiency, and reliability.

Testing should cover the agent runtime, provider integrations, tool execution, session management, protocol behavior, client compatibility, and external integrations.

Performance testing should include representative constrained environments rather than relying exclusively on powerful development machines.

Testing should also examine idle behavior, sustained workloads, concurrent sessions, long-running operations, and failures under resource pressure.

Protocol compatibility should be validated independently of the official TUI.

Security testing should consider unauthorized access, malicious inputs, unsafe tool requests, and unexpected behavior from external integrations.

The developer should determine the testing infrastructure, supported environments, benchmark methodology, and acceptance criteria.

## Documentation and open ecosystem

Typic should provide documentation for users, contributors, integration developers, and client authors.

Documentation should explain the system architecture, service operation, configuration, provider integration, tool system, skills, MCP support, and public protocol.

The public protocol should be sufficiently documented for third parties to implement clients without reverse engineering the official applications.

Developer documentation should explain how to extend Typic while preserving its architectural principles.

The project should encourage interoperability and avoid unnecessary dependence on proprietary internal interfaces.

The developer should determine licensing, contribution policies, compatibility commitments, and governance.

## Versioning

The workspace version in the root `Cargo.toml` is the only source of truth. The service,
clients, and release binary all read it through Cargo; do not hard-code a version anywhere
else.

- A new user-facing feature bumps the minor version: `0.2.0` → `0.3.0`.
- A bug fix or internal change with no new behaviour bumps the patch version:
  `0.3.0` → `0.3.1`.
- A breaking protocol or configuration change gets an explicit migration note and the next
  minor version while the project is pre-1.0.
- Update the version before the final test/build pass, and mention it in the summary. The
  protocol examples in `docs/protocol.md` and the generated `docs/protocol.schema.json`
  should be refreshed at the same time when they change.

Starting at 0.2.0, every feature implementation must include the appropriate version bump.

---

## What Typic should ultimately be

Typic should be a **small, independent, highly capable agent execution service** that can be controlled from virtually any compatible interface.

Its official TUI should be one way to use the system, not the system itself.

Its provider ecosystem should allow users to choose their models without being locked into a particular vendor.

Its tool, skill, and MCP support should allow agents to perform meaningful work without requiring a large monolithic application.

Its architecture should remain practical on resource-constrained hardware while also supporting more demanding environments.

Most importantly, Typic should maintain a clear separation between the resources required to perform a task and the resources required to coordinate that task.

**The goal is not to build the smallest possible agent harness at the expense of functionality. It is to build an agent harness where unnecessary overhead is systematically avoided, capabilities remain modular, and the developer retains control over implementation decisions.**

That is the foundation of Typic.
