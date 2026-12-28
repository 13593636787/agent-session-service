import json, subprocess, sys, uuid, urllib.parse
key='online-smoke-v2-'+uuid.uuid4().hex
thread='thr-'+key; home='home-'+key; turn='turn-'+key
users={'master-agent':'master-agent','ha_agent':'root','uclaw':'uclaw'}
socks={'master-agent':'master.sock','ha_agent':'ha_agent.sock','uclaw':'uclaw.sock'}
failed=[]; pub_id=None; priv_id=None

def p(*x): print(*x,flush=True)
def check(n,ok,d=''):
    p(('PASS' if ok else 'FAIL'),n,d)
    if not ok: failed.append(n)
def call(a,path,method='GET',body=None,expected=200,auth=True,query=None):
    if query: path += ('&' if '?' in path else '?')+urllib.parse.urlencode(query)
    cmd=['sudo','-n','-u',users[a],'--','/usr/bin/curl','-sS','--max-time','45','--unix-socket','/run/agent-session/'+socks[a],'-X',method,'-w','\n%{http_code}']
    if auth: cmd += ['-H','x-openid: '+key,'-H','x-home-id: '+home,'-H','x-subject-kind: user','-H','x-speaker-verification: verified']
    if body is not None: cmd += ['-H','Content-Type: application/json','--data-binary',json.dumps(body,ensure_ascii=False)]
    cmd += ['http://localhost'+path]
    r=subprocess.run(cmd,text=True,capture_output=True,timeout=55,check=True)
    raw,st=r.stdout.rsplit('\n',1); st=int(st); obj=json.loads(raw) if raw else {}
    if st!=expected: raise RuntimeError((a,method,path,st,expected,obj))
    return obj
def safe(n,fn):
    try:return fn()
    except Exception as e:check(n,False,repr(e));return None

def msg(a,suffix,role,ordinal,content):
    return call(a,'/v1/messages','POST',{'thread_id':thread,'manage_memory':False,'message':{'message_id':key+'-'+a+'-'+suffix,'turn_id':turn+'-'+a,'ordinal':ordinal,'role':role,'content':content}})

p('synthetic=',key,'thread=',thread,'home=',home)
try:
    for a in users:
        h=safe(a+' health',lambda a=a:call(a,'/healthz')); check(a+' health',h and h.get('status')=='ok',str(h))
        r=safe(a+' ready',lambda a=a:call(a,'/healthz?ready=true')); check(a+' ready',r and r.get('status')=='ready' and r.get('storage')=='ready' and r.get('model_transport_ready') is True,str(r))
    # read permissions and unsupported admin path
    c=safe('uclaw public read',lambda:call('uclaw','/v1/context/public','POST',{'thread_id':thread})); check('uclaw public read allowed',c is not None,str(c))
    safe('uclaw thread write denied',lambda:call('uclaw','/v1/threads','PUT',{'threadId':thread},403))
    safe('ha public write denied',lambda:call('ha_agent','/v1/memory/public','PUT',{'category':'device_aliases','memory_key':key,'value':{'alias':'a','map':'b'}},403))
    # public thread + messages
    t=safe('thread create',lambda:call('master-agent','/v1/threads','PUT',{'threadId':thread,'threadType':'default','title':'在线回归','touchActivated':True})); check('thread create',t and t.get('threadId')==thread,str(t))
    t2=safe('thread update',lambda:call('master-agent','/v1/threads','PUT',{'threadId':thread,'title':'在线回归-更新','preferences':{'smoke':True}})); check('thread update',t2 and t2.get('title')=='在线回归-更新',str(t2))
    ls=safe('thread list',lambda:call('master-agent','/v1/threads?limit=100')); check('thread list',ls and any(x.get('threadId')==thread for x in ls.get('threads',[])),str(ls))
    for suffix,role,ord_,text in [('u','user',0,'在线回归用户消息'),('t','tool',1,'在线回归工具结果'),('a','assistant',2,'在线回归助手答复')]:
        r=safe('master '+role,lambda suffix=suffix,role=role,ord_=ord_,text=text:msg('master-agent',suffix,role,ord_,text)); check('master '+role+' accepted',r is not None,str(r))
    dup=safe('message duplicate',lambda:msg('master-agent','u','user',0,'在线回归用户消息')); check('message duplicate',dup and dup.get('duplicate') is True,str(dup))
    safe('message conflict',lambda:call('master-agent','/v1/messages','POST',{'thread_id':thread,'manage_memory':False,'message':{'message_id':key+'-master-agent-u','turn_id':turn+'-master-agent','ordinal':0,'role':'user','content':'冲突'}},409))
    pc=safe('master public context',lambda:call('master-agent','/v1/context/public','POST',{'thread_id':thread})); check('public context user assistant only',pc and any(x.get('turn_id')==turn+'-master-agent' and [m['role'] for m in x['messages']]==['user','assistant'] for x in pc.get('recent_turns',[])),str(pc))
    pm=safe('public thread messages',lambda:call('uclaw','/v1/threads/'+thread+'/messages?limit=20&order=asc')); check('public thread messages excludes tool',pm and [x['role'] for x in pm.get('messages',[])]==['user','assistant'],str(pm))
    # private message/turn path for each non-public agent; also master private recent
    for a in ['ha_agent','uclaw']:
        for suffix,role,ord_,text in [('u','user','0',a+' 私有用户消息'),('t','tool','1',a+' 私有工具结果'),('a','assistant','2',a+' 私有助手答复')]:
            r=safe(a+' '+role,lambda a=a,suffix=suffix,role=role,ord_=int(ord_),text=text:msg(a,suffix,role,ord_,text)); check(a+' '+role+' accepted',r is not None,str(r))
        rr=safe(a+' private recent',lambda a=a:call(a,'/v1/context/private/recent','POST',{'thread_id':thread,'turn_count':10})); check(a+' private recent full turn',rr and any(x.get('turn_id')==turn+'-'+a and [m['role'] for m in x['messages']]==['user','tool','assistant'] for x in rr.get('recent_turns',[])),str(rr))
    # private entry write/list/idempotency/clear before thread delete
    eb={'threadId':thread,'parentTurnId':turn+'-ha_agent','entryKind':'smoke_trace','payload':{'case':'online-v2','ok':True},'idempotencyKey':key+'-entry'}
    e=safe('private entry write',lambda:call('ha_agent','/v1/private-entries','POST',eb)); check('private entry write',e and e.get('entry',{}).get('entryKind')=='smoke_trace',str(e))
    ed=safe('private entry duplicate',lambda:call('ha_agent','/v1/private-entries','POST',eb)); check('private entry duplicate',ed and ed.get('duplicate') is True,str(ed))
    el=safe('private entry list',lambda:call('ha_agent','/v1/private-entries?threadId='+urllib.parse.quote(thread))); check('private entry list',el and any(x.get('entryKind')=='smoke_trace' for x in el.get('entries',[])),str(el))
    ec=safe('private entry clear',lambda:call('ha_agent','/v1/private-entries','POST',{'clear':True,'threadId':thread})); check('private entry clear',ec and ec.get('deletedCount')==1,str(ec))
    # public memory CRUD + recall
    pub={'category':'device_aliases','memory_key':'smoke-'+key,'value':{'alias':'宝宝房-'+key[-8:],'map':'儿童房-'+key[-8:]},'source_turn_id':turn}
    x=safe('public memory put',lambda:call('master-agent','/v1/memory/public','PUT',pub)); pub_id=(x or {}).get('memory',{}).get('memory_id'); check('public memory put',bool(pub_id),str(x))
    x=safe('public memory get',lambda:call('ha_agent','/v1/memory/public?category=device_aliases')); check('public memory read',x and any(i.get('memory_id')==pub_id for i in x.get('memories',[])),str(x))
    x=safe('public memory recall',lambda:call('ha_agent','/v1/memory/public/recall','POST',{'thread_id':thread,'query':'宝宝房-'+key[-8:]+' 灯'})); check('public memory recall',x is not None and 'memories' in x,str(x))
    # private memory CRUD/recall/isolation/CAS
    priv={'namespace':'smoke','memory_key':key,'text':'在线回归私有事实 蓝色文件袋-'+key[-8:],'recall_triggers':['蓝色文件袋-'+key[-8:]],'source_thread_id':thread,'source_turn_id':turn}
    x=safe('private memory put',lambda:call('uclaw','/v1/memory/private','PUT',priv)); priv_id=(x or {}).get('memory',{}).get('id'); rev=(x or {}).get('memory',{}).get('row_revision'); check('private memory put',bool(priv_id),str(x))
    x=safe('private memory CAS conflict',lambda:call('uclaw','/v1/memory/private','PUT',{**priv,'id':priv_id,'expected_revision':999,'text':'冲突'},409)); check('private memory CAS conflict',x is not None,str(x))
    x=safe('private memory get',lambda:call('uclaw','/v1/memory/private?namespace=smoke')); check('private memory get',x and any(i.get('id')==priv_id for i in x.get('memories',[])),str(x))
    x=safe('private memory isolation',lambda:call('ha_agent','/v1/memory/private?namespace=smoke')); check('private memory isolation',x is not None and not any(i.get('id')==priv_id for i in x.get('memories',[])),str(x))
    x=safe('private recall model',lambda:call('uclaw','/v1/memory/private/recall','POST',{'thread_id':thread,'query':'蓝色文件袋-'+key[-8:]})); check('private recall model path',x and x.get('degraded') is False and x.get('retrieval_method')=='model',str(x))
    x=safe('private recall fallback',lambda:call('uclaw','/v1/memory/private/recall','POST',{'thread_id':thread,'query':'蓝色文件袋-'+key[-8:],'timeout_ms':0})); check('private recall fallback',x and x.get('degraded') is True and x.get('reason')=='model_bypassed',str(x))
    x=safe('private search model',lambda:call('master-agent','/v1/context/private/search','POST',{'thread_id':thread,'query':'在线回归助手答复','max_turns':5,'max_bytes':4096})); check('private search model response',x and 'turns' in x,str(x))
    x=safe('private search fallback',lambda:call('master-agent','/v1/context/private/search','POST',{'thread_id':thread,'query':'在线回归助手答复','max_turns':5,'max_bytes':4096,'timeout_ms':0})); check('private search fallback',x and x.get('degraded') is True,str(x))
finally:
    # cleanup in dependency-safe order
    if pub_id:
        safe('cleanup public memory',lambda:call('master-agent','/v1/memory/public','DELETE',query={'memory_id':pub_id}))
    if priv_id:
        safe('cleanup private memory',lambda:call('uclaw','/v1/memory/private','DELETE',query={'id':priv_id}))
    safe('cleanup thread',lambda:call('master-agent','/v1/threads/'+thread,'DELETE'))
    x=safe('cleanup private memory verify',lambda:call('uclaw','/v1/memory/private?namespace=smoke')); check('private cleanup verified',x is not None and not any(i.get('id')==priv_id for i in x.get('memories',[])),str(x))
    safe('admin isolation',lambda:call('master-agent','/v1/admin/subjects/'+urllib.parse.quote(key)+':purge','POST',{},403))
p('FAILED CHECKS:',json.dumps(failed,ensure_ascii=False)); sys.exit(bool(failed))
