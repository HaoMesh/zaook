#!/bin/sh
# zaook 示例插件：从 stdin 读取一行 JSON-RPC 请求，向 stdout 输出一行 JSON 响应。
read -r line
case "$line" in
  *'"method":"health"'*)
    printf '%s\n' '{"ok":true,"data":{"status":"healthy","message":"Hello 插件子进程运行正常"}}'
    ;;
  *'"method":"ui"'*)
    printf '%s\n' '{"ok":true,"data":{"title":"Hello 插件","sections":[{"kind":"text","title":"欢迎使用第三方插件","text":"本页面完全由 zaook 宿主渲染：插件只声明结构与数据，不注入任何 HTML、CSS 或 JavaScript。"},{"kind":"kv","items":[{"label":"插件 ID","value":"hello"},{"label":"版本","value":"1.0.0"},{"label":"运行方式","value":"独立子进程 + stdin/stdout JSON-RPC"},{"label":"授予能力","value":"notify.send"}]}],"buttons":[{"label":"发送测试事件","action":"ping"}]}}'
    ;;
  *'"method":"action"'*)
    printf '%s\n' '{"ok":true,"data":{"message":"收到操作请求：插件已完成一次 JSON-RPC 调用并返回结果"}}'
    ;;
  *)
    printf '%s\n' '{"ok":false,"error":"unsupported_method"}'
    ;;
esac
