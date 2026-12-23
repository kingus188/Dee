// Offline CLI fixture. Only synthetic protocol data enters this process.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const args = process.argv.slice(2);
const send = v => process.stdout.write(JSON.stringify(v) + "\n");
const threadId = "01234567-1234-4234-9234-0123456789ab";
const session_id = "21234567-1234-4234-9234-0123456789ab";
const sessionId = "acp-native", turnId = "turn-1";
const privateData = "synthetic-private-config";
const configOptions = [
  { id: "model-id", category: "model", type: "select", currentValue: "b",
    options: [{ options: [{ value: "a", name: "A" }, { value: "b", name: "B" }] }] },
  { id: "level", category: "thought_level", type: "select", options: [{ value: "high" }] },
];
let resumed = false, model, effort, promptId, prompt;
assert(!process.env.PEER_TOKEN && !process.env.OPENAI_API_KEY);
if (args.includes("--help")) {
  console.log(' --sandbox <x> [possible values: read-only, workspace-write, danger-full-access]\n --ask-for-approval\n - untrusted: test\n - on-request: test\n - never: test\n --permission-mode (choices: "default", "acceptEdits", "manual", "bypassPermissions")');
  process.exit();
}
const event = (method, params, id) => send({ method, params:{threadId, turnId, ...params}, id });
function done(text) {
  event("item/completed",{item:{type:"agentMessage",id:"msg",text}});
  event("turn/completed",{turn:{id:turnId,status:"completed"}});
}
const finishClaude = result => send({ type:"result", subtype:"success", session_id, is_error:false, result });
require("node:readline").createInterface({ input:process.stdin }).on("line", line => {
  const m=JSON.parse(line), p=m.params, id=m.id;
  const reply=result=>send({id,result});
  if (args[0]==="app-server") {
    assert.deepEqual(args.slice(1,3),["--listen","stdio://"]);
    switch(m.method) {
      case "initialize": return reply({});
      case "initialized": return;
      case "config/read":
        event("item/commandExecution/requestApproval",{command:"must not run"},"inspect");
        return reply({config:{model:"b",token:privateData}});
      case "model/list": return reply({data:[{model:"a"},{model:"b",displayName:"B",supportedReasoningEfforts:[{reasoningEffort:"high"}],privateData}]});
      case "thread/resume": assert.equal(p.threadId,threadId); resumed=true;
      case "thread/start": assert.equal(p.approvalsReviewer,"user"); return reply({
        thread:{id:threadId}, approvalsReviewer:"user", approvalPolicy:p.approvalPolicy,
        sandbox:{type:p.sandbox.replace(/-([a-z])/g,(_,c)=>c.toUpperCase())}
      });
      case "turn/start": {
        prompt=p.input[0].text;
        if(prompt==="hang"){fs.writeFileSync("pid.next",String(process.pid));fs.renameSync("pid.next","pid");return;}
        if(prompt==="fail"){console.error("private diagnostics"); process.exit(1);}
        if(prompt==="second")assert(resumed);
        if(prompt==="fresh")assert(!resumed);
        if(prompt==="configured"){assert.equal(p.model,"b");assert.equal(p.effort,"high");}
        if(prompt==="grants"){
          event("item/fileChange/requestApproval",{itemId:"edit"},"file");
          event("item/permissions/requestApproval",{permissions:{network:{enabled:true}}},"permission");
          reply({turn:{id:turnId}});
          return;
        }
        event("item/agentMessage/delta",{itemId:"msg",delta:"partial"});
        event("item/agentMessage/delta",{itemId:"alien",delta:"stale",turnId:"earlier"});
        reply({turn:{id:turnId}});
        if(prompt==="wrong" || prompt==="incomplete"){
          if(prompt==="wrong")event("turn/completed",{threadId:"other",turn:{id:turnId,status:"completed"}});
          return process.exit();
        }
        if(prompt==="ask" || prompt==="eof"){
          event("item/commandExecution/requestApproval",{command:"test"},"command");
          if(prompt==="eof")setTimeout(()=>process.exit(),180);
          return;
        }
        if(prompt==="mcp"){
          const meta={codex_approval_kind:"mcp_tool_call",tool_name:"peer_sessions"};
          const params={mode:"form",serverName:"dee",_meta:meta,requestedSchema:{type:"object",properties:{}}};
          event("mcpServer/elicitation/request",{...params,turnId:"other"},"stale");
          event("mcpServer/elicitation/request",{...params,requestedSchema:{type:"object",properties:{input:{type:"string"}}}},"bad");
          event("mcpServer/elicitation/request",params,"good");
          return;
        }
        return done("答复\n第2行");
      }
      case "turn/interrupt":return;
      default:
        if(id==="inspect")return assert(m.error && !m.result);
        if(id==="permission"){
          assert.deepEqual(m.result,{permissions:{network:{enabled:true}},scope:"turn"});
          return done("scoped");
        }
        if(id==="file")return assert.equal(m.result.decision,"decline");
        if(id==="stale")return assert(m.error);
        if(id==="bad")return assert.equal(m.result.action,"decline");
        if(id==="good")return done(m.result.action);
        if(id==="command"){
          assert.equal(m.result.decision,"accept");
          event("item/tool/requestUserInput",{questions:[{id:"x",question:"test?",isSecret:true}]},"input");
        }else if(id==="input"){
          assert.equal(m.result.answers.x.answers[0],"answer");
          done("ok");
        }
    }
  } else if (args.includes("stream-json")) {
    assert(args.includes("--permission-prompt-tool=stdio"));
    if(m.type==="control_request"){
      return send({type:"control_response",response:{subtype:"success",request_id:m.request_id,response:{models:[{value:"b",displayName:"B",supportedEffortLevels:["high"],privateData}]}}});
    }
    if(m.type==="user"){
      prompt=m.message.content;
      send({type:"system",subtype:"init",session_id});
      if(prompt==="start")return finishClaude("claude");
      if(prompt==="second")assert.equal(args[args.indexOf("--resume")+1],session_id);
      if(prompt==="configured"){
        assert.equal(args[args.indexOf("--model")+1],"b");
        assert.equal(args[args.indexOf("--effort")+1],"high");
        return finishClaude("configured");
      }
      const ask=prompt==="question";
      send({type:"control_request",request_id:"c",request:{subtype:"can_use_tool",tool_name:ask?"AskUserQuestion":"Edit",input:ask?{questions:[{question:"Color?",options:[{label:"red"}]}]}:{path:"file"}}});
      if(prompt==="cancel")setTimeout(()=>{send({type:"control_cancel_request",request_id:"c"});finishClaude("cancelled");},150);
    }else if(m.type==="control_response"){
      const r=m.response.response;
      finishClaude(r.updatedInput?.answers?.["Color?"] || r.behavior);
    }
  } else if (args.includes("rpc")){
    assert(args.includes("--no-tools") && args.includes("--no-extensions"));
    if(!args.includes("--no-session") && m.type==="get_state"){
      assert(args.includes("--no-mcp") && args.includes("--no-approve"));
      assert(fs.existsSync(args[args.indexOf("-e")+1]));
      send({type:"extension_ui_request",method:"notify",message:"dee-local-v1:"+args[args.indexOf("--tools")+1]});
    }
    const respond=data=>send({id,type:"response",command:m.type,success:true,data});
    if(m.type==="get_state")return respond({sessionId:threadId,model:{id:"b",provider:"local"}});
    if(m.type==="get_available_models")return respond({models:[{id:"b",provider:"local",reasoning:true,headers:{privateData}}]});
    if(m.type==="get_available_thinking_levels")return respond({levels:["high"]});
    if(m.type==="set_model"){model=m.modelId;return respond({id:model,provider:m.provider});}
    if(m.type==="set_thinking_level"){effort=m.level;return respond();}
    if(m.type==="prompt"){
      assert.equal(model,"b");assert.equal(effort,"high");
      if(m.message==="second")assert.equal(args[args.indexOf("--session")+1],threadId);
      respond();
      send({type:"message_end",message:{role:"assistant",content:[{type:"text",text:"pi"}],stopReason:"stop"}});
      send({type:"agent_end"});
    }
  } else {
    assert.equal(m.jsonrpc,"2.0");
    switch(m.method){
      case "initialize":return reply({protocolVersion:1,agentCapabilities:{loadSession:true}});
      case "session/load":
        assert.equal(p.sessionId,sessionId);resumed=true;
        send({method:"session/update",params:{sessionId,update:{sessionUpdate:"agent_message_chunk",content:{type:"text",text:"history"}}}});
        return reply({configOptions});
      case "session/new":return reply({sessionId,configOptions});
      case "session/set_config_option":
        if(p.configId==="model-id") model=p.value;else effort=p.value;
        return reply({configOptions});
      case "session/prompt":
        prompt=p.prompt[0].text;promptId=id;
        if(prompt==="second")assert(resumed);
        if(args.includes("acp")){assert.equal(model,"b");assert.equal(effort,"high");}
        return send({method:"session/request_permission",id:"acp-ask",params:{sessionId,toolCall:{title:"test"},options:[{kind:"allow_always",optionId:"never"},{kind:"allow_once",optionId:"yes"},{kind:"reject_once",optionId:"no"}]}});
      default:
        assert.equal(id,"acp-ask");
        send({method:"session/update",params:{sessionId,update:{sessionUpdate:"agent_message_chunk",content:{type:"text",text:m.result.outcome.optionId}}}});
        send({id:promptId,result:{stopReason:"end_turn"}});
    }
  }
});
