"""Large-capacity Objective-Geometry Distributional Q-Ensemble + Policy Network (HL-Gauss)
for Ballance Level 01 Zero-Prior RL + AlphaZero Search.

Designed for RTX 4090 BF16 + torch.compile:
- Structured encoder separating 120-dim dynamics/landmarks from 40-dim Rust BVH 3D geometry probes.
- Deep Pre-Norm Residual MLP trunk scaling smoothly from ~4M params (Tier 1) to 16M-32M+ params (Tier 2/3).
- Multi-head Distributional Q-Ensemble (HL-Gauss categorical cross-entropy) supporting:
    * Mean Q (stable Bellman Double-Q TD target)
    * Risk-Seeking Upper-Quantile / Top-k% CVaR Q (boldly explores high-risk WR skips)
    * Ensemble epistemic std (drives Go-Explore Archive priority & curiosity)
- Distilled Policy Head (trained on AlphaZero Search pi_search + Boltzmann Q improvement, ZERO BC-KL lock)
- Pure-Objective Auxiliary Remaining-Time Head (HL-Gauss over 0..120s for millisecond speed resolution)
"""

from __future__ import annotations

import math
from typing import Tuple

import torch
import torch.nn as nn
import torch.nn.functional as F


def hl_gauss_probs(
    targets: torch.Tensor,
    support: torch.Tensor,
    sigma: float,
) -> torch.Tensor:
    """Project scalar targets `[B]` onto categorical bin probabilities `[B, K]` using
    Histogram Loss with Gaussian smoothing (Farebrother et al., 2024 'Stop Regressing')."""
    v_min = support[0]
    v_max = support[-1]
    num_bins = support.shape[0]
    bin_width = (v_max - v_min) / (num_bins - 1)
    # Bin edges: num_bins + 1 points centered on support atoms
    edges = torch.linspace(
        float(v_min - 0.5 * bin_width),
        float(v_max + 0.5 * bin_width),
        num_bins + 1,
        device=targets.device,
        dtype=torch.float32,
    )
    t = targets.to(torch.float32).clamp(v_min, v_max).unsqueeze(-1)  # [B, 1]
    cdf = 0.5 * (1.0 + torch.erf((edges.unsqueeze(0) - t) / (math.sqrt(2.0) * sigma)))
    probs = (cdf[:, 1:] - cdf[:, :-1]).clamp(min=1e-8)
    return probs / probs.sum(dim=-1, keepdim=True)


class ResBlock(nn.Module):
    def __init__(self, dim: int):
        super().__init__()
        self.norm1 = nn.LayerNorm(dim)
        self.fc1 = nn.Linear(dim, dim)
        self.norm2 = nn.LayerNorm(dim)
        self.fc2 = nn.Linear(dim, dim)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        h = self.fc1(F.silu(self.norm1(x)))
        h = self.fc2(F.silu(self.norm2(h)))
        return x + h


class BallanceZeroNet(nn.Module):
    """Unified Distributional Q-Ensemble + Policy + Aux Time network for 160-dim zero-prior obs."""

    def __init__(
        self,
        obs_dim: int = 160,
        geom_dim: int = 40,
        num_actions: int = 12,
        hidden_dim: int = 512,
        num_blocks: int = 4,
        num_ensemble: int = 2,
        num_bins: int = 101,
        v_min: float = -10.0,
        v_max: float = 65.0,
        time_bins: int = 61,
        time_max: float = 120.0,
    ):
        super().__init__()
        self.obs_dim = obs_dim
        self.geom_dim = geom_dim
        self.state_dim = obs_dim - geom_dim
        self.num_actions = num_actions
        self.hidden_dim = hidden_dim
        self.num_blocks = num_blocks
        self.num_ensemble = num_ensemble
        self.num_bins = num_bins
        self.v_min = v_min
        self.v_max = v_max
        self.bin_width = (v_max - v_min) / (num_bins - 1)
        self.hl_sigma = 0.75 * self.bin_width
        self.time_bins = time_bins
        self.time_max = time_max
        self.time_sigma = 0.75 * (time_max / (time_bins - 1))

        self.register_buffer("obs_mean", torch.zeros(obs_dim, dtype=torch.float32))
        self.register_buffer("obs_std", torch.ones(obs_dim, dtype=torch.float32))
        self.register_buffer(
            "support", torch.linspace(v_min, v_max, num_bins, dtype=torch.float32)
        )
        self.register_buffer(
            "time_support", torch.linspace(0.0, time_max, time_bins, dtype=torch.float32)
        )

        # Structured front-end encoders: state/dynamics/landmarks + Rust BVH 3D geometry
        geom_hid = hidden_dim // 2
        self.state_enc = nn.Sequential(
            nn.Linear(self.state_dim, hidden_dim),
            nn.LayerNorm(hidden_dim),
            nn.SiLU(),
        )
        self.geom_enc = nn.Sequential(
            nn.Linear(self.geom_dim, geom_hid),
            nn.LayerNorm(geom_hid),
            nn.SiLU(),
            nn.Linear(geom_hid, geom_hid),
            nn.LayerNorm(geom_hid),
            nn.SiLU(),
        )
        self.fuse = nn.Linear(hidden_dim + geom_hid, hidden_dim)

        self.trunk = nn.ModuleList([ResBlock(hidden_dim) for _ in range(num_blocks)])
        self.out_norm = nn.LayerNorm(hidden_dim)

        # Policy head (independent 1-block adapter so policy distillation doesn't fight Q gradients)
        self.policy_block = ResBlock(hidden_dim)
        self.policy_head = nn.Linear(hidden_dim, num_actions)

        # Distributional Q-Ensemble heads: each outputs [B, num_actions, num_bins]
        self.q_blocks = nn.ModuleList([ResBlock(hidden_dim) for _ in range(num_ensemble)])
        self.q_heads = nn.ModuleList(
            [nn.Linear(hidden_dim, num_actions * num_bins) for _ in range(num_ensemble)]
        )

        # Pure-objective auxiliary remaining-time head (0..120s)
        self.time_head = nn.Linear(hidden_dim, time_bins)

        self._init_weights()

    def _init_weights(self) -> None:
        for m in self.modules():
            if isinstance(m, nn.Linear):
                nn.init.orthogonal_(m.weight, gain=1.0)
                nn.init.zeros_(m.bias)
        nn.init.orthogonal_(self.policy_head.weight, gain=0.01)
        for qh in self.q_heads:
            nn.init.orthogonal_(qh.weight, gain=0.05)

    def set_obs_stats(self, mean: torch.Tensor, std: torch.Tensor) -> None:
        self.obs_mean.copy_(mean.to(self.obs_mean.device, dtype=torch.float32))
        self.obs_std.copy_(std.clamp(min=1e-2).to(self.obs_std.device, dtype=torch.float32))

    def encode(self, obs: torch.Tensor) -> torch.Tensor:
        x = ((obs.float() - self.obs_mean) / self.obs_std).clamp(-10.0, 10.0)
        xs = self.state_enc(x[:, : self.state_dim])
        xg = self.geom_enc(x[:, self.state_dim :])
        h = self.fuse(torch.cat([xs, xg], dim=-1))
        for blk in self.trunk:
            h = blk(h)
        return F.silu(self.out_norm(h))

    def forward(
        self, obs: torch.Tensor
    ) -> Tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
        """Returns:
        - `policy_logits`: `[B, A]`
        - `q_logits`: `[E, B, A, K]` (ensemble distributional Q logits)
        - `time_logits`: `[B, K_t]`
        """
        h = self.encode(obs)
        policy_logits = self.policy_head(self.policy_block(h))
        b = obs.shape[0]
        q_list = [
            qh(qb(h)).view(b, self.num_actions, self.num_bins)
            for qb, qh in zip(self.q_blocks, self.q_heads, strict=True)
        ]
        q_logits = torch.stack(q_list, dim=0)  # [E, B, A, K]
        time_logits = self.time_head(h)
        return policy_logits, q_logits, time_logits

    def q_stats(
        self, q_logits: torch.Tensor, top_frac: float = 0.15
    ) -> Tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
        """Compute from `[E, B, A, K]` logits:
        - `q_mean`: `[B, A]` ensemble mean expected Q
        - `q_top`: `[B, A]` risk-seeking upper-tail CVaR (top `top_frac` of distribution)
        - `q_std`: `[B, A]` ensemble epistemic disagreement (std across ensemble heads)
        """
        probs = F.softmax(q_logits.float(), dim=-1)  # [E, B, A, K]
        atoms = self.support  # [K]
        q_each = (probs * atoms).sum(dim=-1)  # [E, B, A]
        q_mean = q_each.mean(dim=0)
        q_std = q_each.std(dim=0, unbiased=False) if self.num_ensemble > 1 else torch.zeros_like(q_mean)

        # Average distribution across ensemble for smooth upper-tail CVaR
        p_avg = probs.mean(dim=0)  # [B, A, K]
        cdf = torch.cumsum(p_avg, dim=-1)
        tail_thresh = 1.0 - top_frac
        prev_cdf = F.pad(cdf[..., :-1], (1, 0), value=0.0)
        in_tail = (cdf - tail_thresh).clamp(min=0.0) - (prev_cdf - tail_thresh).clamp(min=0.0)
        q_top = (in_tail * atoms).sum(dim=-1) / in_tail.sum(dim=-1).clamp(min=1e-6)
        return q_mean, q_top, q_std

    def q_min_mean(self, q_logits: torch.Tensor) -> Tuple[torch.Tensor, torch.Tensor]:
        """Compute Clipped Ensemble Min-Q `[B, A]` and Mean-Q `[B, A]` for zero-overestimation Bellman backups."""
        probs = F.softmax(q_logits.float(), dim=-1)  # [E, B, A, K]
        q_each = (probs * self.support).sum(dim=-1)  # [E, B, A]
        return q_each.min(dim=0).values, q_each.mean(dim=0)

    def expected_time(self, time_logits: torch.Tensor) -> torch.Tensor:
        probs = F.softmax(time_logits.float(), dim=-1)
        return (probs * self.time_support).sum(dim=-1)

    def count_parameters(self) -> int:
        return sum(p.numel() for p in self.parameters())
