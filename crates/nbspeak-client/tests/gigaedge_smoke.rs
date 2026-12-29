//! 真实 quality48 模型冒烟：初始化、处理、销毁。
//! 运行：`cargo test -p nbspeak-client gigaedge_smoke -- --nocapture`

use nbspeak_client::gigaedge::GigaEdge;

#[test]
fn gigaedge_smoke_real_model_init_process_destroy() {
    // SDK 契约：输入必须是 768 采样（16ms 跳步）的倍数
    const SDK_CHUNK: usize = 768;
    let input = vec![0.0f32; SDK_CHUNK];
    let mut output = vec![0.0f32; 960 * 4];

    let mut giga = GigaEdge::open_default(48000).expect("真实 quality48 模型初始化必须成功");
    assert_eq!(giga.sample_rate(), 48000);

    let mut non_empty_beats = 0;
    for beat in 0..20 {
        let produced = giga
            .process(&input, &mut output)
            .unwrap_or_else(|e| panic!("第 {beat} 拍处理失败：{e:?}"));
        assert!(produced <= output.len());
        if produced > 0 {
            non_empty_beats += 1;
            assert!(
                output[..produced].iter().all(|s| s.is_finite()),
                "输出必须是有限数值"
            );
        }
    }
    assert!(non_empty_beats > 0, "20 拍内模型应至少产生一次输出");

    drop(giga);
}
