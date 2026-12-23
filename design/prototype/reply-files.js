// Bot 汇总和终端文件编辑器共用同一组示例文件。
window.REPLY_FILES = (() => {
  const timings = [
    ['登录', 'login', 126, 112], ['商品列表', 'catalog', 192, 148],
    ['购物车', 'cart', 108, 96], ['创建订单', 'checkout', 236, 185],
    ['订单详情', 'orders', 145, 132], ['退款', 'refund', 171, 159]
  ];
  const items = {
    report: {
      name: 'smoke-report.md', title: '完整验证报告', size: '1.2 KB', language: 'Markdown',
      lines: ['# 冒烟测试报告', '', 'staging · shop-api v0.2.2', '',
        '**24 项测试全部通过**，3 个副本均已就绪。创建订单的 P95 耗时从 236 ms 降至 185 ms。', '',
        '## 接口耗时', '', '![P95 耗时对照图](latency.png)', '',
        '## 验证范围', '', '每组运行 4 项用例，覆盖正常请求、无效输入、访问控制和重复提交。', '',
        '测试使用模拟支付服务，上线前仍需验证真实支付回调。', '',
        '[配对数据](pairs.csv) · [测试日志](smoke.log#L8)']
    },
    chart: { name: 'latency.png', title: '耗时对照图', size: '58 KB' },
    data: { name: 'pairs.csv', title: '配对数据', size: '132 B', language: 'CSV',
      lines: ['endpoint,baseline_ms,current_ms', ...timings.map((r) => r.slice(1).join(','))] },
    log: { name: 'smoke.log', title: '测试日志', size: '0.5 KB', language: '日志', line: 8,
      lines: ['09:26:40  START  shop-api v0.2.2', '09:26:41  READY  staging 3/3',
        ...timings.map(([, key, , ms], i) => '09:27:0' + i + '  PASS   ' + key.padEnd(10) + ms + ' ms'),
        '09:27:06  DONE   24/24 passed'] }
  };
  return { root: '/home/deploy/reports/v0.2.2', items, timings };
})();
