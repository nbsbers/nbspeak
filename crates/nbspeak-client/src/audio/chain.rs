//! 麦克风处理链路节点与顺序配置。

use serde::{Deserialize, Serialize};

/// 麦克风处理链路节点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessingNode {
    NoiseGate,
    Normalizer,
    Denoise,
}

impl ProcessingNode {
    pub const ALL: [ProcessingNode; 3] = [
        ProcessingNode::NoiseGate,
        ProcessingNode::Normalizer,
        ProcessingNode::Denoise,
    ];

    pub fn id(self) -> &'static str {
        match self {
            ProcessingNode::NoiseGate => "noise_gate",
            ProcessingNode::Normalizer => "normalizer",
            ProcessingNode::Denoise => "denoise",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ProcessingNode::NoiseGate => "噪声门限",
            ProcessingNode::Normalizer => "音量归一化",
            ProcessingNode::Denoise => "GigaEdge 降噪",
        }
    }
}

/// 链路中的一个节点及其启用状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainNode {
    pub node: ProcessingNode,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

impl ChainNode {
    pub fn new(node: ProcessingNode, enabled: bool) -> ChainNode {
        ChainNode { node, enabled }
    }
}

/// 默认顺序：GigaEdge 降噪 → 噪声门限 → 音量归一化，全部开启。
pub fn default_chain() -> Vec<ChainNode> {
    [
        ProcessingNode::Denoise,
        ProcessingNode::NoiseGate,
        ProcessingNode::Normalizer,
    ]
    .into_iter()
    .map(|node| ChainNode::new(node, true))
    .collect()
}

/// 发行版固定链路：降噪可选开关，门限与归一化始终开启。
pub fn client_chain(denoise_enabled: bool) -> Vec<ChainNode> {
    vec![
        ChainNode::new(ProcessingNode::Denoise, denoise_enabled),
        ChainNode::new(ProcessingNode::NoiseGate, true),
        ChainNode::new(ProcessingNode::Normalizer, true),
    ]
}

/// 规范化配置：去重、补全缺失节点，保留已有顺序。
pub fn normalize_chain(chain: Vec<ChainNode>) -> Vec<ChainNode> {
    let mut out: Vec<ChainNode> = Vec::with_capacity(ProcessingNode::ALL.len());
    for node in chain {
        if !out.iter().any(|existing| existing.node == node.node) {
            out.push(node);
        }
    }
    for node in ProcessingNode::ALL {
        if !out.iter().any(|existing| existing.node == node) {
            out.push(ChainNode::new(node, true));
        }
    }
    out
}
