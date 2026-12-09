"""Separate-trunk Actor-Critic ResMLP for Ballance HS01 BC warmstart & PPO/SIL.

Actor and Critic use completely independent residual trunks so that Critic value-loss
gradients during PPO startup never corrupt BC-pretrained Actor features.
"""

from __future__ import annotations

from typing import Iterator

import torch
import torch.nn as nn


class ResBlock(nn.Module):
    def __init__(self, dim: int):
        super().__init__()
        self.norm1 = nn.LayerNorm(dim)
        self.fc1 = nn.Linear(dim, dim)
        self.norm2 = nn.LayerNorm(dim)
        self.fc2 = nn.Linear(dim, dim)
        self.act = nn.SiLU()

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        h = self.fc1(self.act(self.norm1(x)))
        h = self.fc2(self.act(self.norm2(h)))
        return x + h


class ResTrunk(nn.Module):
    def __init__(self, in_dim: int, hidden_dim: int, num_blocks: int):
        super().__init__()
        self.in_proj = nn.Linear(in_dim, hidden_dim)
        self.blocks = nn.ModuleList([ResBlock(hidden_dim) for _ in range(num_blocks)])
        self.out_norm = nn.LayerNorm(hidden_dim)
        self.act = nn.SiLU()

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        h = self.in_proj(x)
        for block in self.blocks:
            h = block(h)
        return self.act(self.out_norm(h))


class BallanceActorCritic(nn.Module):
    """Independent Actor and Critic residual trunks with built-in observation normalization."""

    def __init__(
        self,
        obs_dim: int = 96,
        num_actions: int = 9,
        hidden_dim: int = 256,
        num_blocks: int = 3,
    ):
        super().__init__()
        self.obs_dim = obs_dim
        self.num_actions = num_actions
        self.hidden_dim = hidden_dim
        self.num_blocks = num_blocks

        self.register_buffer("obs_mean", torch.zeros(obs_dim, dtype=torch.float32))
        self.register_buffer("obs_std", torch.ones(obs_dim, dtype=torch.float32))
        # Asymmetric Actor-Critic mask: set actor_obs_mask[16:37]=0, [51]=0 for Reference-Free Actor!
        self.register_buffer("actor_obs_mask", torch.ones(obs_dim, dtype=torch.float32))

        self.actor_trunk = ResTrunk(obs_dim, hidden_dim, num_blocks)
        self.policy_head = nn.Linear(hidden_dim, num_actions)

        self.critic_trunk = ResTrunk(obs_dim, hidden_dim, num_blocks)
        self.value_head = nn.Linear(hidden_dim, 1)

        for m in self.modules():
            if isinstance(m, nn.Linear):
                nn.init.orthogonal_(m.weight, gain=1.0)
                nn.init.zeros_(m.bias)
        nn.init.orthogonal_(self.policy_head.weight, gain=0.01)
        nn.init.orthogonal_(self.value_head.weight, gain=1.0)

    def set_obs_stats(self, mean: torch.Tensor, std: torch.Tensor) -> None:
        self.obs_mean.copy_(mean)
        self.obs_std.copy_(std.clamp(min=1e-3))

    def enable_reference_free_actor(self) -> None:
        """Zero out reference-line tracking features [16:37] (d0, lookaheads, v_ref, v_err) and [51] (dist_to_ref)
        for the Actor ONLY (asymmetric Actor-Critic), freeing the policy to discover off-reference WR lines!"""
        self.actor_obs_mask.fill_(1.0)
        self.actor_obs_mask[16:37] = 0.0
        self.actor_obs_mask[51] = 0.0

    def normalize(self, obs: torch.Tensor) -> torch.Tensor:
        return ((obs - self.obs_mean) / self.obs_std).clamp(-10.0, 10.0)

    def actor_parameters(self) -> Iterator[nn.Parameter]:
        yield from self.actor_trunk.parameters()
        yield from self.policy_head.parameters()

    def critic_parameters(self) -> Iterator[nn.Parameter]:
        yield from self.critic_trunk.parameters()
        yield from self.value_head.parameters()

    def actor_logits(self, obs: torch.Tensor) -> torch.Tensor:
        return self.policy_head(self.actor_trunk(self.normalize(obs) * self.actor_obs_mask))

    def critic_value(self, obs: torch.Tensor) -> torch.Tensor:
        return self.value_head(self.critic_trunk(self.normalize(obs))).squeeze(-1)

    def forward(self, obs: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor]:
        x = self.normalize(obs)
        logits = self.policy_head(self.actor_trunk(x * self.actor_obs_mask))
        value = self.value_head(self.critic_trunk(x)).squeeze(-1)
        return logits, value

    @torch.inference_mode()
    def act_greedy(self, obs: torch.Tensor) -> torch.Tensor:
        return self.actor_logits(obs).argmax(dim=-1)
