'use strict';

const $ = (selector, scope = document) => scope.querySelector(selector);
const esc = (value) => String(value ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const state = {projects:[], detail:null, novel:null, novelNumber:null, providers:[], jobs:[], view:'studio', tab:'source', chapterId:null, loading:true, error:null, editingSource:false, needsRender:false, jobFilter:'all', busy:false};
const modal = $('#modal');
const labels = {novel_outline:'生成小说大纲', novel_chapter:'创作小说章节', characters:'提取角色', portrait:'生成角色三视图', script:'生成章节分镜', images:'生成分镜画面', videos:'生成视频片段', compose:'合成章节短剧'};
const statusLabels = {queued:'等待中', running:'执行中', succeeded:'已完成', completed:'已完成', failed:'失败', cancelled:'已取消', imported:'已导入', script_ready:'分镜就绪', images_ready:'画面就绪', video_ready:'成片就绪'};
const navItems = [{id:'studio',icon:'▤',name:'创作工作台'},{id:'novel',icon:'✎',name:'小说创作'},{id:'characters',icon:'♙',name:'角色资产'},{id:'jobs',icon:'◷',name:'生成任务'},{id:'models',icon:'⌘',name:'模型连接'}];
let toastTimer, pollTimer, confirmCallback, providerModelRequest, characterPreviewTimer, referenceViewer;
const providerModelSources = new WeakMap();
const deletedJobIds = new Set();
const project = () => state.detail?.project;
const chapters = () => state.detail?.chapters || [];
const characters = () => state.detail?.characters || [];
const chapter = () => chapters().find(c => c.id === state.chapterId) || chapters()[0];
const activeJobs = () => state.jobs.filter(j => ['queued','running'].includes(j.status));
const projectJobs = () => state.jobs.filter(j => j.project_id === project()?.id);
const charCount = value => [...(value || '')].length;
const writtenChapters = () => chapters().filter(c=>c.content?.trim());
const novelBusy = () => projectJobs().some(j=>['queued','running'].includes(j.status));
const novelEntries = () => state.novel?.outline?.length ? state.novel.outline : chapters().map(c=>({number:c.number,title:c.title,summary:c.summary||''}));
const nextNovelEntry = () => state.novel?.outline?.find(entry=>!writtenChapters().some(c=>c.number===entry.number));
const pendingNovelJob = (kind, number, chapterId) => projectJobs().find(j=>['queued','running'].includes(j.status)&&j.kind===kind&&(kind==='novel_outline'||chapterId&&j.chapter_id===chapterId||Number(j.payload?.chapter_number)===number));
const shortDate = value => value ? new Intl.DateTimeFormat('zh-CN',{month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hour12:false}).format(new Date(value)) : '';

function mediaUrl(value) {
  if (typeof value !== 'string') return '';
  if (/^\/media\/[A-Za-z0-9._/-]+$/.test(value) && !value.includes('..')) return value;
  if (/^data:image\/(png|jpe?g|webp|gif);base64,[A-Za-z0-9+/=]+$/i.test(value)) return value;
  try { const u = new URL(value); return ['http:','https:'].includes(u.protocol) ? u.href : ''; } catch { return ''; }
}

async function api(path, options = {}) {
  const response = await fetch(path,{...options,headers:{...(options.body ? {'Content-Type':'application/json'} : {}),...options.headers}});
  const type = response.headers.get('content-type') || '';
  let value;
  if (type.includes('json')) value = await response.json();
  else value = await response.text();
  if (!response.ok) {
    const error = new Error(value?.error || (typeof value === 'string' && value.length < 500 ? value : `请求失败 (${response.status})`));
    error.status = response.status;
    throw error;
  }
  return value;
}
const post = (path, body = {}) => api(path,{method:'POST',body:JSON.stringify(body)});
const put = (path, body) => api(path,{method:'PUT',body:JSON.stringify(body)});

function toast(message, type = '') {
  clearTimeout(toastTimer);
  $('#toast').innerHTML = `<div class="toast-item ${esc(type)}">${esc(message)}</div>`;
  toastTimer = setTimeout(() => { $('#toast').innerHTML = ''; }, type === 'error' ? 7000 : 3800);
}
function formError(message) {
  const el = $('#form-error',modal);
  if(el) { el.innerHTML = `<div class="notice error modal-error">${esc(message)}</div>`; el.scrollIntoView({block:'nearest'}); }
  else toast(message,'error');
}
function closeModal() { clearTimeout(characterPreviewTimer); closeReferenceViewer(); cancelProviderModelLookup(); modal.close(); modal.innerHTML = ''; confirmCallback = null; if(state.needsRender&&!state.editingSource){state.needsRender=false;render();} }
function openModal(title, subtitle, body, footer, wide = false) {
  clearTimeout(characterPreviewTimer);
  closeReferenceViewer();
  cancelProviderModelLookup();
  if (modal.open) modal.close();
  modal.className = wide ? 'wide' : '';
  modal.innerHTML = `<div class="modal-header"><div><h2 id="modal-title">${esc(title)}</h2>${subtitle ? `<p>${esc(subtitle)}</p>` : ''}</div><button class="btn ghost icon" data-action="close-modal" aria-label="关闭对话框">×</button></div>${body}${footer || ''}`;
  modal.showModal();
  const providerForm = $('#provider-form', modal);
  if (providerForm) rememberProviderModelSource(providerForm);
}
function footer(label, formId, extra = '') { return `<div class="modal-footer">${extra}<button class="btn" type="button" data-action="close-modal">取消</button><button class="btn primary" type="submit" form="${formId}">${esc(label)}</button></div>`; }
function confirmDialog(title, message, callback, danger = false) {
  openModal(title,'',`<div class="modal-body"><p class="confirm-text">${esc(message)}</p><div id="form-error"></div></div>`,`<div class="modal-footer"><button class="btn" data-action="close-modal">取消</button><button class="btn ${danger?'danger':'primary'}" data-action="confirm">${danger?'确认删除':'继续'}</button></div>`);
  confirmCallback = callback;
}

function navHtml(mobile = false) {
  return navItems.map(n => `<button class="${mobile?'':'nav-btn '}${state.view===n.id?'active':''}" data-action="navigate" data-view="${n.id}" ${state.view===n.id?'aria-current="page"':''}><span class="nav-icon" aria-hidden="true">${n.icon}</span><span>${n.name}</span>${!mobile && n.id==='jobs' && activeJobs().length ? `<span class="nav-count">${activeJobs().length}</span>` : ''}</button>`).join('');
}

function render() {
  state.needsRender=false;
  const p = project();
  $('#app').innerHTML = `<div class="app-shell"><aside class="sidebar"><div class="brand"><img class="brand-symbol" src="/icon.png" alt="" width="34" height="34"><div><div class="brand-name">1516短剧工厂</div><div class="brand-caption">STORYFORGE</div></div></div><div class="workspace-label">创作空间</div><nav class="nav" aria-label="主导航">${navHtml()}</nav><div class="sidebar-project"><div class="workspace-label">当前作品</div>${p?`<div class="project-mini"><div class="project-mini-title">${esc(p.title)}</div><div class="dim" style="font-size:10px">${chapters().length} 个章节 · ${characters().length} 位角色</div><button class="text-link" style="font-size:10px;margin-top:9px" data-action="project-settings">作品设置 ↗</button></div>`:`<div class="muted" style="font-size:11px;padding:0 12px">还没有开始的作品</div>`}</div><div class="sidebar-bottom"><div class="local-card row"><span class="avatar">创</span><div><div style="color:var(--text)">本地创作空间</div><div class="dim" style="font-size:10px">作品保存在此设备</div></div></div><div class="server-status"><span class="status-dot ${state.error?'offline':''}"></span> ${state.error?'Rust 服务连接失败':'Rust 服务已连接'}</div></div></aside><div class="main-shell"><header class="topbar"><div class="mobile-brand" role="img" aria-label="1516短剧工厂"><img class="brand-symbol" src="/icon.png" alt="" width="34" height="34"></div><div class="breadcrumb"><span class="muted">工作空间</span><span class="slash">/</span>${state.projects.length?`<select id="project-select" aria-label="切换作品">${state.projects.map(v=>`<option value="${esc(v.id)}" ${p?.id===v.id?'selected':''}>${esc(v.title)}</option>`).join('')}</select>`:`<span>我的作品</span>`}</div><span class="spacer"></span><span class="local-label">LOCAL WORKSPACE</span><button class="btn small novel-create-entry" data-action="create-novel">✎ 按思路写小说</button><button class="btn small" data-action="import"><span aria-hidden="true">＋</span> 导入小说</button></header><main class="main-content" id="main" tabindex="-1">${state.error?errorHtml():state.loading?loadingHtml():pageHtml()}</main></div><nav class="mobile-nav" aria-label="移动导航">${navHtml(true)}</nav></div>`;
}
function loadingHtml() { return `<div class="loading-panel" aria-label="正在加载作品"><div class="skeleton"></div><div class="skeleton"></div><div class="skeleton"></div></div>`; }
function errorHtml() { return `<div class="error-page"><h1>工作台暂时无法连接</h1><p>${esc(state.error)}</p><button class="btn primary" data-action="reload">重新连接</button></div>`; }
function pageHtml() { return state.view==='novel'?novelHtml():state.view==='models'?modelsHtml():state.view==='characters'?charactersHtml():state.view==='jobs'?jobsHtml():studioHtml(); }

function stepperHtml() {
  const p=project(), cast=characters(), shots=chapters().some(c=>c.script?.shots?.length), videos=chapters().some(c=>c.video_url);
  const ready=cast.length>0 && cast.every(c=>c.locked && c.reference_image_url);
  const completed=[!!p,ready,shots,videos];
  const step=completed.findIndex(done=>!done);
  const items=[['导入小说','自动识别小说章节'],['角色定稿','固定形象与参考图'],['章节分镜','逐章改编与生成'],['短剧成片','生成片段并合成']];
  return `<div class="stepper" aria-label="制作流程">${items.map(([title,hint],i)=>`<div class="step ${completed[i]?'done':i===step?'current':''}"><span class="step-number">${completed[i]?'✓':`0${i+1}`}</span><div><span class="step-title">${title}</span><small>${hint}</small></div></div>`).join('')}</div>`;
}
function studioHtml() {
  const p = project();
  return `<div class="page-heading"><div><div class="eyebrow">STORY INTO MOTION</div><h1>${p?esc(p.title):'把故事，交给镜头'}</h1><p class="subtitle">${p?`${esc(p.style)} · ${esc(p.aspect_ratio)} 画幅 · ${chapters().length} 个章节`:'从一部小说出发，完成属于你的 AI 短剧。'}</p></div>${p?`<div class="row"><button class="btn small ghost" data-action="project-settings">作品设置</button><button class="btn small" data-action="export">↓ 导出项目</button></div>`:`<span class="tag">创作工作台</span>`}</div>${stepperHtml()}${p?workspaceHtml():emptyStudioHtml()}${p?`<div class="section-heading"><h2>生成动态 <small style="margin-left:7px">${activeJobs().filter(j=>j.project_id===p.id).length} 个进行中</small></h2><button class="text-link" data-action="navigate" data-view="jobs" style="font-size:11px">查看全部 ↗</button></div><div class="activity-strip" id="studio-activity">${projectJobs().slice(0,3).map(j=>jobHtml(j)).join('')||'<div class="empty-activity">任务开始后，生成进度会显示在这里。</div>'}</div>`:''}`;
}
function emptyStudioHtml() {
  return `<div class="empty-workspace"><div class="empty-copy"><div class="empty-kicker"><span aria-hidden="true">▤</span> 你的下一部作品，从这里开始</div><h2>让纸上的世界<br><span>在镜头里发生。</span></h2><p>导入小说，建立角色档案，逐章生成剧本和分镜。用同一套人物形象，讲完一个完整的故事。</p><div class="row wrap"><button class="btn primary" data-action="import">＋ 导入我的小说</button><button class="btn" data-action="create-novel">✎ 按思路写小说</button><button class="btn ghost" data-action="demo">试试示例小说 ↗</button></div><p class="footnote">支持 TXT / Markdown · 可粘贴正文 · 自定义模型地址</p></div><div class="empty-art" aria-hidden="true"><div class="page-stack"><div class="paper-back"></div><div class="paper-front"><div class="paper-tiny">A STORY WAITING TO HAPPEN</div><div class="paper-head">故事<br>未完待续</div><div class="paper-rule"></div><div class="paper-line"></div><div class="paper-line medium"></div><div class="paper-line"></div><div class="paper-line short"></div><div class="paper-footer"><span>第一章</span><span>TO BE CONTINUED</span></div></div></div><div class="art-caption">每个故事，都值得被看见。</div></div></div><div class="empty-features"><span>小说自动分章</span><span>角色形象锁定</span><span>第三方模型接入</span><span>作品保存在本地</span></div>`;
}
function novelHtml() {
  const p=project(), plan=state.novel, written=writtenChapters(), entries=novelEntries(), next=nextNovelEntry(), busy=novelBusy();
  const entry=entries.find(v=>v.number===state.novelNumber)||entries[0];
  const c=entry&&chapters().find(v=>v.number===entry.number&&v.content?.trim());
  const outlineJob=pendingNovelJob('novel_outline'),nextJob=next&&pendingNovelJob('novel_chapter',next.number),rewriteJob=c&&pendingNovelJob('novel_chapter',c.number,c.id);
  const heading=`<div class="page-heading"><div><div class="eyebrow">ONE CHAPTER AT A TIME</div><h1>小说创作</h1><p class="subtitle">${p?`${esc(p.title)} · 已写 ${written.length} 章 · 一次生成一章，确认后继续`:'给出一个故事思路，从章节大纲开始，逐章写成小说。'}</p></div><div class="row wrap">${p?'<button class="btn small" data-action="novel-studio">进入短剧工作台 ↗</button>':''}<button class="btn primary small" data-action="create-novel">✎ 按思路写小说</button></div></div>`;
  if(!p) return `${heading}<div class="large-empty"><div class="symbol" aria-hidden="true">✎</div><h2>把一个想法，写成一个故事</h2><p>写下故事的起点、人物与想表达的主题。先生成可编辑的章节大纲，再逐章创作正文；写好的章节可直接制作成短剧。</p><button class="btn primary" data-action="create-novel">按思路写小说</button></div>`;
  const hasOutline=!!plan?.outline?.length;
  const intro=plan?.idea?`<p class="novel-idea">${esc(plan.idea)}</p>`:'<p class="muted">还没有填写故事思路。导入的小说可在下方阅读与编辑；从新想法开始，请创建一部新作品。</p>';
  const jobs=projectJobs().filter(j=>['novel_outline','novel_chapter'].includes(j.kind)).slice(0,3);
  return `${heading}<section class="novel-brief" aria-label="小说创作设定"><div class="row between wrap"><h2>故事思路</h2><button class="btn small ghost" data-action="novel-settings" ${busy?'disabled':''}>编辑创作设定</button></div>${intro}<div class="novel-facts"><span>${esc(plan?.genre||'题材未限定')}</span><span>计划 ${plan?.chapter_count||12} 章</span><span>每章约 ${plan?.target_words||2000} 字</span>${plan?.writing_style?`<span>文风：${esc(plan.writing_style)}</span>`:''}</div></section>${busy?'<div class="notice novel-notice" role="status">本作品已有执行或等待任务，设定、大纲和正文暂时只读；可继续添加其他生成任务。</div>':''}${!state.providers.some(v=>v.kind==='text'&&v.enabled)?'<div class="notice novel-notice">小说创作需要文本模型。<button class="text-link" data-action="add-provider" data-kind="text">添加文本模型连接 ↗</button></div>':''}<div class="row between wrap novel-toolbar"><div><h2>章节大纲</h2><p class="subtitle">${hasOutline?'可调整未写章节的标题与梗概，已写章节的大纲保持固定。':written.length?'已有小说正文，可直接阅读、修改并进入短剧制作。':'先生成大纲，确认故事走向后再写第一章。'}</p></div><div class="row wrap">${hasOutline?`<button class="btn small" data-action="edit-novel-outline" ${busy?'disabled':''}>编辑大纲</button>`:''}<button class="btn small" data-action="generate" data-kind="novel_outline" ${outlineJob||written.length||!plan?.idea?'disabled':''} ${written.length?'title="已有正文，不能重新生成整书大纲"':''}>${outlineJob?(outlineJob.status==='running'?'大纲正在生成':'大纲已入队'):hasOutline?'重新生成大纲':'生成章节大纲'}</button></div></div><div class="novel-workspace"><aside class="chapter-sidebar"><div class="panel-header"><span class="panel-title">${hasOutline?'章节计划':'已有章节'}</span><span class="tag">${entries.length} 章</span></div><div class="chapter-list">${entries.map(v=>{const body=chapters().find(ch=>ch.number===v.number&&ch.content?.trim());return `<button class="chapter-item ${entry?.number===v.number?'active':''}" data-action="select-novel-chapter" data-number="${v.number}" ${entry?.number===v.number?'aria-current="true"':''}><span class="chapter-num">${String(v.number).padStart(2,'0')}</span><span style="min-width:0"><span class="chapter-title">${esc(body?.title||v.title)}</span><span class="chapter-meta ${body?'has-script':''}" style="display:block">${body?`${charCount(body.content).toLocaleString()} 字 · 已写`:next?.number===v.number?'待写 · 下一章':'待写'}</span></span></button>`;}).join('')||'<div class="empty-inline">大纲生成后，章节会显示在这里。</div>'}</div></aside><section class="editor" aria-label="小说章节阅读与编辑"><div class="editor-header"><span class="panel-title">${c?'章节正文':entry?'章节梗概':'开始创作'}</span><span class="spacer"></span>${c?`<span class="tag green">${charCount(c.content).toLocaleString()} 字</span>`:''}</div><div class="editor-body">${c?sourceHtml(c):entry?`<h2 class="chapter-heading">${esc(entry.title)}</h2><p class="novel-outline-summary">${esc(entry.summary)}</p><div class="notice">${next?.number===entry.number?'这是下一章。生成前可先编辑大纲，确认后只创作这一章正文。':'将按章节顺序创作，请先完成前面的章节。'}</div>`:`<div class="center-empty"><div class="symbol" aria-hidden="true">✎</div><h3>先确定故事的走向</h3><p>完善故事思路，再让文本模型生成章节大纲。每次只生成一章，方便阅读和调整。</p><button class="btn primary" data-action="${plan?.idea?'generate':'novel-settings'}" ${plan?.idea?'data-kind="novel_outline"':''} ${(plan?.idea?outlineJob:busy)?'disabled':''}>${plan?.idea?(outlineJob?(outlineJob.status==='running'?'大纲正在生成':'大纲已入队'):'生成章节大纲'):'填写故事思路'}</button></div>`}</div><div class="editor-footer"><span class="hint">${hasOutline&&!next?'计划章节已全部完成，可逐章编辑或制作短剧。':next?`下一章：${esc(next.title)}`:'生成大纲后可逐章创作正文。'}</span><div class="row wrap">${c?`<button class="btn small ghost" data-action="novel-rewrite" data-id="${esc(c.id)}" ${rewriteJob||state.editingSource?'disabled':''}>${rewriteJob?(rewriteJob.status==='running'?'本章正在创作':'本章已入队'):'重新生成本章'}</button>`:''}${hasOutline&&next?`<button class="btn primary small" data-action="generate" data-kind="novel_chapter" ${nextJob||state.editingSource?'disabled':''}>${nextJob?(nextJob.status==='running'?'本章正在创作':'本章已入队'):written.length?'生成下一章':'生成第一章'}</button>`:hasOutline?'<span class="tag green">全书已完成</span>':''}</div></div></section></div><div class="section-heading"><h2>小说生成动态</h2><button class="text-link" data-action="navigate" data-view="jobs">查看全部 ↗</button></div><div class="activity-strip" id="novel-activity">${jobs.map(j=>jobHtml(j,true)).join('')||'<div class="empty-activity">大纲和章节任务会显示在这里，可取消、重试或删除记录。</div>'}</div>`;
}

function workspaceHtml() {
  const c=chapter();
  return `<div class="workspace-grid"><aside class="chapter-sidebar"><div class="panel-header"><span class="panel-title">章节目录</span><span class="tag">${chapters().length}</span></div><div class="chapter-list">${chapters().map(v=>`<button class="chapter-item ${c?.id===v.id?'active':''}" data-action="select-chapter" data-id="${esc(v.id)}" ${c?.id===v.id?'aria-current="true"':''}><span class="chapter-num">${String(v.number).padStart(2,'0')}</span><span style="min-width:0"><span class="chapter-title">${esc(v.title)}</span><span class="chapter-meta ${v.script?'has-script':''}" style="display:block">${v.script?`${v.script.shots.length} 个分镜`:charCount(v.content).toLocaleString()+' 字 · 待改编'}</span></span></button>`).join('')||'<div class="empty-inline">暂无章节，请导入小说。</div>'}</div></aside><section class="editor" aria-label="章节编辑区"><div class="editor-header"><div class="tabs" role="tablist" aria-label="章节视图">${[['source','小说原文'],['shots','章节分镜'],['video','短剧成片']].map(([id,label])=>`<button class="tab ${state.tab===id?'active':''}" role="tab" aria-selected="${state.tab===id}" data-action="tab" data-tab="${id}">${label}</button>`).join('')}</div><span class="spacer"></span>${c?`<span class="tag">${esc(statusLabels[c.status]||c.status)}</span>`:''}</div><div class="editor-body">${c?(state.tab==='source'?sourceHtml(c):state.tab==='shots'?shotsHtml(c):videoHtml(c)):'<div class="center-empty"><h3>暂无章节</h3><p>导入小说后开始创作。</p><button class="btn primary" data-action="import">导入小说</button></div>'}</div>${c?editorFooterHtml(c):''}</section><aside class="cast-panel"><div class="panel-header"><span class="panel-title">角色一致性</span><button class="text-link" data-action="navigate" data-view="characters" style="font-size:10px">管理 ↗</button></div><div class="cast-content"><p class="cast-intro">角色档案跨章节共享。确认形象后锁定，让每个镜头使用同一套人物设定。</p>${characters().length?characters().slice(0,5).map((v,i)=>`<div class="cast-mini"><div class="character-avatar tone-${i%3}">${avatarHtml(v)}</div><div style="min-width:0"><div class="cast-name">${esc(v.name)} <span style="font-size:9px;color:${v.locked?'var(--green)':'var(--dim)'}">${v.locked?'已锁定':'待定稿'}</span></div><div class="cast-brief">${esc(v.appearance)}</div></div><button class="btn ghost icon" style="margin-left:auto" data-action="edit-character" data-id="${esc(v.id)}" aria-label="编辑${esc(v.name)}">↗</button></div>`).join(''):`<div class="cast-empty"><div class="big" aria-hidden="true">♙</div><p>还没有角色档案<br>先从小说中提取角色</p></div>`}<button class="btn small" data-action="generate" data-kind="characters" style="width:100%">${characters().length?'重新提取角色':'从小说提取角色'}</button><div class="consistency-card"><h4>让人物始终如一</h4><p>角色设定 + 固定服装 + 参考图<br>先生成或添加参考图，确认后锁定，再开始章节分镜。</p></div></div></aside></div><div class="work-meta"><span>${esc(project().author||'未署名')}</span><span>共 ${chapters().reduce((sum,v)=>sum+charCount(v.content),0).toLocaleString()} 字</span><span>本地保存 · 生成内容需接入模型</span></div>`;
}
function avatarHtml(c) { const url=mediaUrl(c.reference_image_url),initial=Array.from(c.name||'人')[0];return url?`<img data-character-avatar data-avatar-initial="${esc(initial)}" src="${esc(url)}" alt="${esc(c.name)}参考图" loading="lazy" referrerpolicy="no-referrer">`:esc(initial); }
function sourceHtml(c) {
  const busy=state.view==='novel'&&novelBusy();
  return `<div class="row between" style="margin-bottom:17px"><h2 class="chapter-heading" style="margin:0">${esc(c.title)}</h2>${!state.editingSource?`<button class="btn small ghost" data-action="edit-source" ${busy?'disabled':''}>编辑原文</button>`:''}</div>${state.editingSource?`${state.view==='novel'?`<label class="novel-chapter-title">章节标题<input id="chapter-title" required maxlength="200" value="${esc(c.title)}"></label>`:''}<textarea id="chapter-content" class="chapter-editor" aria-label="章节正文">${esc(c.content)}</textarea><div class="row wrap" style="margin-top:12px"><span class="muted" style="font-size:10px">修改原文会清除本章已生成的分镜和媒体。</span><span class="spacer"></span><button class="btn small" data-action="cancel-source">取消</button><button class="btn primary small" data-action="save-source" ${busy?'disabled':''}>保存</button></div>`:`<div class="novel-text">${esc(c.content)}</div>`}`;
}
function shotsHtml(c) {
  if(!c.script?.shots?.length) return `<div class="center-empty"><div class="symbol" aria-hidden="true">▧</div><h3>故事，准备进入分镜</h3><p>先完成角色参考图并锁定档案，再将本章改编为包含画面、对白和运镜的分镜脚本。</p><div class="row wrap" style="justify-content:center"><button class="btn primary" data-action="generate" data-kind="script" data-chapter="${esc(c.id)}">生成本章分镜</button><button class="btn" data-action="add-shot">手动添加镜头</button></div></div>`;
  return `<div class="row between" style="margin-bottom:16px"><div><h2 style="font-size:17px">${esc(c.script.title||c.title)}</h2><div class="dim" style="font-size:10px;margin-top:4px">${c.script.shots.length} 个镜头 · 约 ${c.script.shots.reduce((n,s)=>n+s.duration_seconds,0)} 秒</div></div><button class="btn ghost small" data-action="add-shot">＋ 镜头</button></div>${c.script.summary?`<p class="chapter-summary">${esc(c.script.summary)}</p>`:''}<div class="shot-list">${c.script.shots.map(s=>shotHtml(s)).join('')}</div>`;
}
function shotHtml(s) {
  const image=mediaUrl(s.image_url),video=mediaUrl(s.video_url), cast=s.character_ids.map(id=>characters().find(c=>c.id===id)?.name||'未知角色');
  return `<article class="shot-card"><div class="shot-card-header"><span class="shot-number">SHOT ${String(s.number).padStart(2,'0')}</span><span class="muted">${esc(s.camera)}</span><span class="spacer"></span><span class="dim">${s.duration_seconds}s</span><button class="btn ghost small" data-action="edit-shot" data-id="${esc(s.id)}">编辑</button></div><div class="shot-content"><div class="shot-thumbnail ${project().aspect_ratio==='16:9'?'landscape':''}">${video?`<video src="${esc(video)}" controls preload="none" ${image?`poster="${esc(image)}"`:''} aria-label="镜头 ${s.number} 视频"></video>`:image?`<img src="${esc(image)}" alt="镜头 ${s.number} 分镜画面" loading="lazy" referrerpolicy="no-referrer">`:'<span>画面待生成</span>'}</div><div><p class="shot-description">${esc(s.description)}</p>${s.dialogue?`<div class="shot-dialogue">${esc(s.dialogue)}</div>`:''}${s.narration?`<p class="muted" style="font-size:10px;margin-top:8px">旁白：${esc(s.narration)}</p>`:''}<div class="shot-cast">${cast.map(name=>`<span class="tag">${esc(name)}</span>`).join('')||'<span class="dim" style="font-size:10px">空镜</span>'}</div></div></div><details class="shot-prompts"><summary>查看生成提示词</summary><p><span class="dim">画面</span> ${esc(s.image_prompt)}</p><p><span class="dim">视频</span> ${esc(s.video_prompt)}</p></details><div class="shot-card-footer"><button class="btn ghost small" data-action="generate" data-kind="images" data-shot="${esc(s.id)}">${image?'重新生成画面':'生成画面'}</button><button class="btn small" data-action="generate" data-kind="videos" data-shot="${esc(s.id)}">${video?'重新生成片段':'生成视频'}</button></div></article>`;
}
function videoHtml(c) {
  const url=mediaUrl(c.video_url);
  if(url) return `<video class="video-preview" src="${esc(url)}" controls preload="metadata" aria-label="章节短剧成片"></video><div class="output-actions"><a class="btn primary" href="${esc(url)}" download>↓ 下载成片</a><button class="btn" data-action="subtitles">导出字幕</button></div><p class="muted" style="font-size:11px;text-align:center;margin-top:15px">字幕以独立 SRT 文件导出。</p>`;
  const shots=c.script?.shots||[],ready=shots.filter(s=>s.video_url).length;
  return `<div class="center-empty"><div class="symbol" aria-hidden="true">▷</div><h3>属于本章的银幕，即将亮起</h3><p>${shots.length?`已有 ${ready} / ${shots.length} 个视频片段。所有镜头生成完成后，可合成为本章短剧。`:'完成分镜与视频片段后，在这里预览本章成片。'}</p>${shots.length?`<button class="btn primary" data-action="generate" data-kind="${ready===shots.length?'compose':'videos'}">${ready===shots.length?'合成本章短剧':'生成本章视频片段'}</button>`:`<button class="btn" data-action="tab" data-tab="shots">进入章节分镜</button>`}</div>`;
}
function editorFooterHtml(c) {
  const shots=c.script?.shots||[], images=shots.filter(s=>s.image_url).length,videos=shots.filter(s=>s.video_url).length;
  return `<div class="editor-footer"><span class="hint">${state.tab==='source'?'按章节推进，每一步都由你掌控。':state.tab==='shots'?`画面 ${images}/${shots.length} · 视频 ${videos}/${shots.length}`:'按分镜顺序合成章节短剧。'}</span><div class="row">${state.tab==='source'?`<button class="btn primary small" data-action="generate" data-kind="script">${c.script?'重新生成分镜':'生成本章分镜'} ↗</button>`:state.tab==='shots'?`<button class="btn small" data-action="generate" data-kind="images">生成本章画面</button><button class="btn primary small" data-action="generate" data-kind="videos">生成视频片段 ↗</button>`:`<button class="btn primary small" data-action="generate" data-kind="compose">合成本章短剧</button>`}</div></div>`;
}

function jobHtml(j, full=false) {
  const active=['queued','running'].includes(j.status),success=['succeeded','completed'].includes(j.status),cancelled=j.status==='cancelled',deletable=['queued','succeeded','completed','failed','cancelled'].includes(j.status);
  const running=j.status==='running',queued=j.status==='queued',queuePosition=queued?state.jobs.filter(v=>v.status==='queued').findIndex(v=>v.id===j.id)+1:0;
  return `<div class="job-row ${full?'job-page-row':''}"><span class="job-status-icon ${success?'succeeded':esc(j.status)}" aria-hidden="true">${active?'◷':success?'✓':cancelled?'−':'!'}</span><div class="job-info"><div class="job-title">${esc(labels[j.kind]||j.kind)} ${full||active?`<span class="tag ${running?'orange':''}" style="margin-left:7px">${esc(statusLabels[j.status]||j.status)}</span>`:''}</div><div class="job-message">${esc(j.message||statusLabels[j.status]||j.status)}</div>${full && j.error?`<div class="job-error">${esc(j.error)}</div>`:''}</div>${running?`<div class="job-progress"><progress value="${Math.max(0,Math.min(100,j.progress||0))}" max="100" aria-label="任务进度"></progress><span>${j.progress||0}%</span></div>`:queued?`<span class="job-waiting-position">${queuePosition?`全局等待第 ${queuePosition} 位`:'等待执行'}</span>`:`<span class="job-time">${esc(shortDate(j.updated_at))}</span>`}<div class="row job-actions">${active?`<button class="btn ghost small" data-action="cancel-job" data-id="${esc(j.id)}">取消</button>`:['failed','cancelled'].includes(j.status)?`<button class="btn small" data-action="retry-job" data-id="${esc(j.id)}">重试</button>`:''}${deletable?`<button class="btn ghost danger small" data-action="delete-job" data-id="${esc(j.id)}">删除</button>`:''}</div></div>`;
}
async function deleteJobRecord(id) {
  let alreadyRemoved = false;
  try {
    await api(`/api/jobs/${encodeURIComponent(id)}`, { method: 'DELETE' });
  } catch (error) {
    if (error.status === 409) {
      closeModal();
      try { await refresh(); }
      catch {
        const job = state.jobs.find(j => j.id === id);
        if (job?.status === 'queued') job.status = 'running';
        render();
      }
      toast(error.message || '任务已开始生成，正在生成的任务不能删除。', 'error');
      return;
    }
    if (error.status !== 404) throw error;
    alreadyRemoved = true;
  }
  deletedJobIds.add(id);
  state.jobs = state.jobs.filter(j => j.id !== id);
  closeModal();
  render();
  try {
    await refresh();
    toast(alreadyRemoved ? '该任务记录已不存在，列表已更新。' : '任务记录已删除，生成的媒体已保留。', 'success');
  } catch {
    toast('任务记录已删除；列表刷新失败，请稍后刷新。', 'error');
  }
}

function jobsHtml() {
  const jobs=(project()?projectJobs():state.jobs).filter(j=>state.jobFilter==='all'||(state.jobFilter==='active'?['queued','running'].includes(j.status):state.jobFilter==='succeeded'?['completed','succeeded'].includes(j.status):j.status===state.jobFilter));
  const running=state.jobs.filter(j=>j.status==='running').length,waiting=state.jobs.filter(j=>j.status==='queued').length;
  return `<div class="page-heading"><div><h1>生成任务</h1><p class="subtitle">${project()?esc(project().title)+' · ':''}任务按执行顺序显示，排队位次包含所有作品。</p></div><button class="btn small" data-action="refresh">↻ 刷新</button></div><div class="job-queue-summary" role="status"><span>全局队列</span><strong>${running} 个正在执行</strong><strong>${waiting} 个等待中</strong><span class="muted">按加入顺序执行，可继续添加任务。</span></div><div class="row between" style="margin-bottom:17px"><span class="muted" style="font-size:11px">${jobs.length} 个任务</span><select id="job-filter" class="job-filter" aria-label="筛选任务状态">${[['all','全部任务'],['active','进行中'],['succeeded','已完成'],['failed','失败'],['cancelled','已取消']].map(([k,v])=>`<option value="${k}" ${state.jobFilter===k?'selected':''}>${v}</option>`).join('')}</select></div><div class="jobs-container activity-strip" id="jobs-list">${jobs.length?jobs.map(j=>jobHtml(j,true)).join(''):`<div class="center-empty"><div class="symbol">◷</div><h3>这里还没有生成任务</h3><p>从工作台开始生成角色、分镜或视频，进度会自动更新。</p><button class="btn" data-action="navigate" data-view="studio">进入创作工作台</button></div>`}</div>`;
}
function charactersHtml() {
  const cast=characters();
  return `<div class="page-heading"><div><h1>角色资产</h1><p class="subtitle">固定人物的外貌、服装与参考图。新生成的三视图会展示正面、侧面与背面。</p></div>${project()?`<div class="row"><button class="btn small" data-action="add-character">＋ 手动创建</button><button class="btn primary small" data-action="generate" data-kind="characters">从小说提取角色</button></div>`:''}</div>${!project()?`<div class="large-empty"><div class="symbol">♙</div><h2>先开始一个故事</h2><p>导入小说后，即可建立跨章节共享的角色档案。</p><button class="btn primary" data-action="import">导入小说</button></div>`:!cast.length?`<div class="large-empty"><div class="symbol">♙</div><h2>故事里的人，值得被记住</h2><p>从小说提取角色，或手动建立人物。补充参考图后锁定形象，后续镜头将复用这些设定。</p><div class="row wrap" style="justify-content:center"><button class="btn primary" data-action="generate" data-kind="characters">提取小说角色</button><button class="btn" data-action="add-character">手动创建角色</button></div></div>`:`<div class="settings-note">${cast.filter(c=>c.locked).length} / ${cast.length} 位角色已锁定。先生成或填写参考图，再锁定角色；解锁并修改设定后，请重新生成受影响的镜头。</div><div class="character-grid">${cast.map((c,i)=>`<article class="character-card"><div class="row"><div class="character-avatar tone-${i%3}">${avatarHtml(c)}</div><div><h3>${esc(c.name)}</h3><span class="dim" style="font-size:10px">${esc(c.aliases.join(' / ')||'主角色档案')}</span></div><span class="spacer"></span><span class="tag ${c.locked?'green':'orange'}">${c.locked?'已锁定':'待定稿'}</span></div>${referencePanelHtml(c.reference_image_url,c.name,'card')}<p class="character-description">${esc(c.appearance)}</p>${c.wardrobe?`<div class="character-property"><span class="label">服装</span><span>${esc(c.wardrobe)}</span></div>`:''}${c.voice?`<div class="character-property"><span class="label">声音</span><span>${esc(c.voice)}</span></div>`:''}<div class="character-property"><span class="label">参考</span><span>${c.reference_image_url?'已设置参考图':'尚未添加参考图'}</span></div><div class="character-footer"><span class="dim mono" style="font-size:9px">V${c.version} · SEED ${c.seed}</span><button class="btn ghost small" data-action="edit-character" data-id="${esc(c.id)}">${c.locked?'查看档案':'编辑档案'} ↗</button></div><div class="row" style="margin-top:10px"><button class="btn small" data-action="generate" data-kind="portrait" data-character="${esc(c.id)}" ${c.locked?'disabled':''}>生成三视图</button><button class="btn small ${c.locked?'ghost':'primary'}" data-action="toggle-lock" data-id="${esc(c.id)}">${c.locked?'解锁角色':'锁定形象'}</button></div></article>`).join('')}</div>`}`;
}
function modelsHtml() {
  const sections=[['text','文','文本模型','用于小说创作、角色提取与章节分镜'],['image','画','图像模型','用于角色参考图与分镜画面'],['video','影','视频模型','用于分镜视频片段生成']];
  return `<div class="settings-layout"><div class="page-heading"><div><h1>模型连接</h1><p class="subtitle">接入自己的模型服务，让创作拥有更多可能。</p></div><button class="btn primary small" data-action="add-provider">＋ 添加模型</button></div><div class="settings-note">支持自定义 Base URL、API Key 和模型名称。文本及图像采用 OpenAI 兼容协议；视频支持通用 JSON 接口和 MiniMax-H3（Gradio）登录，可同步返回成片或异步轮询。通用接口可自定义请求模板与响应字段。密钥仅保存在本地服务端，保存后不会回显。</div>${sections.map(([kind,symbol,title,hint])=>`<section class="provider-section"><div class="provider-heading"><h2>${title}</h2><small>${hint}</small><span class="spacer"></span><span class="tag">${state.providers.filter(p=>p.kind===kind).length} 个连接</span></div><div class="provider-list">${state.providers.filter(p=>p.kind===kind).map(p=>`<div class="provider-row"><div class="provider-icon">${symbol}</div><div style="min-width:0;flex:1"><div class="provider-title">${esc(p.name)} <span class="tag ${p.enabled?'green':''}">${p.enabled?'已启用':'已停用'}</span>${p.has_api_key?'<span class="tag">密钥已保存</span>':''}</div><div class="provider-meta"><span class="mono">${esc(p.model)}</span><span>${esc(p.base_url)}</span></div></div><div class="row"><button class="btn small ghost" data-action="test-provider" data-id="${esc(p.id)}">测试连接</button><button class="btn small" data-action="edit-provider" data-id="${esc(p.id)}">配置</button></div></div>`).join('')||`<div class="provider-empty"><span>还没有连接${title}。</span><button class="btn small" data-action="add-provider" data-kind="${kind}">＋ 添加${title}</button></div>`}</div></section>`).join('')}<div class="section-heading"><h2>关于角色一致性</h2></div><div class="config-help">人物分镜需要支持参考图的图像接口。请在图像模型配置中选择“图像参考方式”：标准图片编辑或服务商支持的自定义网关方式。固定种子仅作为辅助；角色形象应以参考图和锁定设定共同约束。</div></div>`;
}

async function loadProject(id, {keepChapter=false}={}) {
  if (!id) {state.detail=null;state.novel=null;state.novelNumber=null;state.chapterId=null;return;}
  const [detail,novel]=await Promise.all([api(`/api/projects/${encodeURIComponent(id)}`),api(`/api/projects/${encodeURIComponent(id)}/novel`)]);
  state.detail=detail;state.novel=novel;
  if(!keepChapter || !detail.chapters.some(c=>c.id===state.chapterId)) state.chapterId=detail.chapters[0]?.id||null;
  const entries=novelEntries();
  if(!keepChapter||!entries.some(v=>v.number===state.novelNumber)) state.novelNumber=entries[0]?.number||null;
  if(state.view==='novel'&&state.novelNumber) state.chapterId=detail.chapters.find(c=>c.number===state.novelNumber)?.id||state.chapterId;
  localStorage.setItem('storyforge-project',id);
}
async function refresh({renderPage=true}={}) {
  const [projects,providers,jobs]=await Promise.all([api('/api/projects'),api('/api/providers'),api('/api/jobs')]);
  state.projects=projects;state.providers=providers;state.jobs=sortJobs(jobs);
  if(project() && projects.some(p=>p.id===project().id)) await loadProject(project().id,{keepChapter:true});
  else if(projects.length) await loadProject(projects[0].id);
  else {state.detail=null;state.novel=null;state.novelNumber=null;state.chapterId=null;localStorage.removeItem('storyforge-project');}
  if(renderPage) render();
}
function sortJobs(jobs) {
  const visible=jobs.filter(j=>!deletedJobIds.has(j.id));
  return [
    ...visible.filter(j=>j.status==='running').reverse(),
    ...visible.filter(j=>j.status==='queued').reverse(),
    ...visible.filter(j=>!['queued','running'].includes(j.status)),
  ];
}
async function bootstrap() {
  state.loading=true;state.error=null;render();
  try {
    const [projects,providers,jobs]=await Promise.all([api('/api/projects'),api('/api/providers'),api('/api/jobs')]);
    state.projects=projects;state.providers=providers;state.jobs=sortJobs(jobs);
    const saved=localStorage.getItem('storyforge-project');
    await loadProject(projects.find(p=>p.id===saved)?.id||projects[0]?.id);
  } catch(e) {state.error=e.message;}
  state.loading=false;render();schedulePoll();
}
function schedulePoll() { clearTimeout(pollTimer);pollTimer=setTimeout(poll,activeJobs().length?2200:7000); }
async function poll() {
  try {
    const next=sortJobs(await api('/api/jobs'));
    const changed=next.some(j=>['succeeded','completed','failed','cancelled'].includes(j.status) && state.jobs.some(old=>old.id===j.id && ['queued','running'].includes(old.status)));
    const lockChanged=next.some(j=>j.project_id===project()?.id&&['queued','running'].includes(j.status))!==novelBusy();
    state.jobs=next;
    if(changed && project()) await loadProject(project().id,{keepChapter:true});
    if((changed||lockChanged)&&modal.open) state.needsRender=true;
    if(!modal.open && !state.editingSource && !state.loading && !state.error) {
      if(changed || state.view==='jobs' || state.view==='novel'&&lockChanged) render();
      else if(state.view==='studio' && $('#studio-activity')) $('#studio-activity').innerHTML=projectJobs().slice(0,3).map(j=>jobHtml(j)).join('')||'<div class="empty-activity">任务开始后，生成进度会显示在这里。</div>';
      else if(state.view==='novel' && $('#novel-activity')) $('#novel-activity').innerHTML=projectJobs().filter(j=>['novel_outline','novel_chapter'].includes(j.kind)).slice(0,3).map(j=>jobHtml(j,true)).join('')||'<div class="empty-activity">大纲和章节任务会显示在这里，可取消、重试或删除记录。</div>';
    }
  } catch { /* Keep the current editor intact during a temporary connection failure. */ }
  schedulePoll();
}

function importDialog() {
  openModal('导入小说','让故事从文字开始。系统会自动识别章节标题。',`<form id="import-form" data-form="import" class="modal-body form-stack"><div id="form-error"></div><label class="dropzone" id="dropzone"><span class="drop-icon" aria-hidden="true">↥</span><strong id="file-label">点击选择文件，或拖拽到这里</strong><span>TXT / Markdown，最大 10 MB · 支持 UTF-8 与 GB18030</span><input id="novel-file" type="file" accept=".txt,.md,.markdown,text/plain,text/markdown"></label><div class="field-grid"><label>作品名称<input name="title" maxlength="100" required placeholder="给这个故事一个名字"></label><label>作者 <span class="dim">（可选）</span><input name="author" maxlength="100" placeholder="作者署名"></label></div><label>小说正文<textarea class="import-text" id="import-content" name="content" required placeholder="也可以直接粘贴小说正文…\n\n第一章 雾中的来信\n……"></textarea><span class="hint">支持“第一章”“第 1 回”“Chapter 1”或 Markdown 标题；没有标题时按段落分章。</span></label><div class="field-grid"><label>视觉风格<select name="style"><option>电影写实</option><option>国风动漫</option><option>日系动画</option><option>水墨古风</option><option>赛博朋克</option><option>复古胶片</option></select></label><label>画面比例<select name="aspect_ratio"><option value="9:16">9:16 · 竖屏短剧</option><option value="16:9">16:9 · 横屏电影</option><option value="1:1">1:1 · 方形画面</option></select></label></div></form>`,footer('导入并创建作品','import-form','<span class="footnote">导入与分章在本地完成</span>'),true);
}
async function readNovelFile(file) {
  if(!file)return;
  if(file.size>10*1024*1024)throw new Error('小说文件不能超过 10 MB。');
  if(!/\.(txt|md|markdown)$/i.test(file.name))throw new Error('请选择 TXT 或 Markdown 文件。');
  const buffer=await file.arrayBuffer();let text;
  try{text=new TextDecoder('utf-8',{fatal:true}).decode(buffer);}catch{text=new TextDecoder('gb18030').decode(buffer);}
  $('#import-content',modal).value=text.replace(/^\uFEFF/,'');
  const title=$('[name=title]',modal);if(!title.value)title.value=file.name.replace(/\.[^.]+$/,'').slice(0,100);
  $('#file-label',modal).textContent=`${file.name} · ${(file.size/1024).toFixed(1)} KB`;
}
function novelPlanFields(plan={}, fixedCount=false) {
  return `<label>故事思路<textarea name="idea" rows="5" required maxlength="10000" placeholder="例如：一名能听见旧物记忆的修复师，在修复一封百年前的家书时，发现自己的身世与一桩失踪案有关。写下主角、背景、冲突与结局方向…">${esc(plan.idea||'')}</textarea><span class="hint">这是整部小说的创作依据，可填写人物关系、世界设定和故事走向。</span></label><div class="field-grid"><label>小说题材<input name="genre" maxlength="100" value="${esc(plan.genre||'')}" placeholder="例如：都市悬疑、古风言情、科幻冒险"></label><label>计划章节数<input name="chapter_count" type="number" min="1" max="200" step="1" required value="${plan.chapter_count||12}" ${fixedCount?'readonly':''}>${fixedCount?'<span class="hint">已有大纲，保留当前章节数。</span>':''}</label></div><label>写作风格<textarea name="writing_style" rows="3" maxlength="2000" placeholder="例如：第三人称、节奏明快、对白自然，每章结尾留有悬念。">${esc(plan.writing_style||'')}</textarea></label><label>每章目标字数<input name="target_words" type="number" min="300" max="5000" step="1" required value="${plan.target_words||2000}"><span class="hint">300–5000 字，为模型的近似目标；每次只生成一章正文。</span></label>`;
}
function createNovelDialog() {
  openModal('按思路写小说','先创建作品和创作设定，再选择文本模型生成大纲。',`<form id="novel-create-form" data-form="novel-create" class="modal-body form-stack"><div id="form-error"></div><div class="field-grid"><label>作品名称<input name="title" required maxlength="100" placeholder="给新故事一个名字"></label><label>作者 <span class="dim">（可选）</span><input name="author" maxlength="100" placeholder="作者署名"></label></div>${novelPlanFields()}<div class="field-grid"><label>短剧视觉风格<select name="style">${['电影写实','国风动漫','日系动画','水墨古风','赛博朋克','复古胶片'].map(v=>`<option>${v}</option>`).join('')}</select></label><label>短剧画面比例<select name="aspect_ratio"><option value="9:16">9:16 · 竖屏短剧</option><option value="16:9">16:9 · 横屏电影</option><option value="1:1">1:1 · 方形画面</option></select></label></div></form>`,footer('创建小说作品','novel-create-form','<span class="footnote">创建作品不会调用模型</span>'),true);
}
function novelPlanDialog() {
  if(novelBusy()) throw new Error('请等待本作品的生成任务完成，或先取消任务。');
  openModal('小说创作设定','修改后的设定用于后续创作，已写正文会保留。',`<form id="novel-plan-form" data-form="novel-plan" class="modal-body form-stack"><div id="form-error"></div>${novelPlanFields(state.novel,!!state.novel?.outline?.length)}</form>`,footer('保存创作设定','novel-plan-form'),true);
}
function novelOutlineDialog() {
  if(novelBusy()) throw new Error('请等待本作品的生成任务完成，或先取消任务。');
  const outline=state.novel?.outline||[], written=new Set(writtenChapters().map(c=>c.number));
  if(!outline.length) throw new Error('请先生成章节大纲。');
  openModal('编辑章节大纲','保存后，下一章将使用更新后的故事走向。',`<form id="novel-outline-form" data-form="novel-outline" class="modal-body form-stack"><div id="form-error"></div><div class="notice">已写章节的大纲保持固定，未写章节可自由调整。修改未来大纲不会自动改写已有正文。</div>${outline.map(entry=>`<fieldset class="novel-outline-entry" data-outline-number="${entry.number}" ${written.has(entry.number)?'disabled':''}><legend>第 ${entry.number} 章 ${written.has(entry.number)?'· 已写，保持固定':'· 待写'}</legend><label>章节标题<input name="title" required maxlength="160" value="${esc(entry.title)}"></label><label>章节梗概<textarea name="summary" rows="4" required maxlength="2000">${esc(entry.summary)}</textarea></label></fieldset>`).join('')}</form>`,footer('保存章节大纲','novel-outline-form'),true);
}
function novelGenerationDialog(kind, chapterId) {
  if(!project()) {createNovelDialog();return;}
  if(state.editingSource) throw new Error('请先保存或取消当前正文编辑，再添加生成任务。');
  const plan=state.novel, c=chapterId&&chapters().find(v=>v.id===chapterId), next=nextNovelEntry();
  if(!plan?.idea?.trim()) {novelPlanDialog();return;}
  if(kind==='novel_outline'&&writtenChapters().length) throw new Error('已有章节正文，不能重新生成整书大纲。');
  if(kind==='novel_chapter'&&!plan.outline.length) throw new Error('请先生成并确认章节大纲。');
  if(kind==='novel_chapter'&&!c&&!next) throw new Error('计划中的章节已全部完成。');
  const providers=state.providers.filter(v=>v.kind==='text'&&v.enabled);
  if(!providers.length) {state.view='models';render();toast('请先添加并启用文本模型连接。');providerDialog(null,'text');return;}
  const target=c||next;
  if(pendingNovelJob(kind,target?.number,c?.id)) throw new Error(kind==='novel_outline'?'大纲已有执行或等待任务，请勿重复添加。':'本章已有执行或等待任务，请勿重复添加。');
  const scope=kind==='novel_outline'?`${plan.outline.length?'重新生成会替换当前大纲。':''}根据故事思路规划 ${plan.chapter_count} 章，只生成标题和梗概，不生成整书正文。`:c?`重新创作「${c.title}」，替换本章正文并清除本章分镜、图片和视频。后续已写章节不会自动重写。`:`只创作第 ${target.number} 章「${target.title}」，目标约 ${plan.target_words} 字。完成后请先阅读、修改，再继续下一章。`;
  openModal(kind==='novel_outline'?'生成章节大纲':c?'重新生成本章':`创作第 ${target.number} 章`,'选择已连接的文本模型。',`<form id="generate-form" data-form="generate" data-kind="${kind}" data-chapter="${esc(c?.id||'')}" data-novel-number="${kind==='novel_chapter'?target.number:''}" class="modal-body form-stack"><div id="form-error"></div><div class="notice">${esc(scope)}</div><label>使用模型<select name="provider_id" required>${providers.map(v=>`<option value="${esc(v.id)}">${esc(v.name)} · ${esc(v.model)}</option>`).join('')}</select></label><p class="muted" style="font-size:11px;line-height:1.8">任务按加入顺序排队执行，可继续添加其他生成任务，并在“生成任务”查看全局排队位次、取消或重试。模型调用可能产生费用。</p></form>`,footer(c?'确认重写本章':'开始生成','generate-form'));
}

function projectDialog() {
  const p=project();if(!p)return;
  openModal('作品设置','修改视觉风格或画幅后，需要重新生成对应媒体。',`<form id="project-form" data-form="project" class="modal-body form-stack"><div id="form-error"></div><label>作品名称<input name="title" value="${esc(p.title)}" required maxlength="100"></label><label>作者<input name="author" value="${esc(p.author)}" maxlength="100"></label><label>作品简介<textarea name="description" rows="3">${esc(p.description)}</textarea></label><div class="field-grid"><label>视觉风格<input name="style" value="${esc(p.style)}" required maxlength="100"></label><label>画面比例<select name="aspect_ratio">${['9:16','16:9','1:1'].map(v=>`<option ${v===p.aspect_ratio?'selected':''}>${v}</option>`).join('')}</select></label></div><div class="divider"></div><div class="row between"><span class="muted" style="font-size:11px">删除会移除本作的章节、角色及任务记录。</span><button type="button" class="btn small danger" data-action="delete-project">删除作品</button></div></form>`,footer('保存设置','project-form'));
}
function characterDialog(id) {
  const c=characters().find(v=>v.id===id),locked=!!c?.locked;
  const val=(key)=>esc(c?.[key]||'');
  openModal(c?`${c.name} · 角色档案`:'建立新角色',locked?'角色已锁定。需要调整设定时，请先解锁。':'形象确定后添加参考图并锁定，所有章节会共享此档案。',`<form id="character-form" data-form="character" data-id="${esc(id||'')}" class="modal-body form-stack"><div id="form-error"></div>${c?`<div class="row"><div class="character-avatar" style="width:54px;height:65px;font-size:25px">${avatarHtml(c)}</div><div><span class="tag ${locked?'green':'orange'}">${locked?'已锁定':'待定稿'}</span><div class="dim" style="font-size:10px;margin-top:5px">档案版本 V${c.version}</div></div><span class="spacer"></span>${locked?`<button type="button" class="btn small" data-action="unlock-edit" data-id="${esc(id)}">解锁并编辑</button>`:`<button type="button" class="btn small" data-action="portrait-editor" data-id="${esc(id)}">保存并生成三视图</button>`}</div>`:''}<div id="character-reference-preview">${referencePanelHtml(c?.reference_image_url||'',c?.name||'角色','editor')}</div><fieldset style="border:0;margin:0;padding:0;min-width:0" ${locked?'disabled':''}><div class="form-stack"><div class="field-grid"><label>角色名称<input name="name" value="${val('name')}" required maxlength="100"></label><label>别名<input name="aliases" value="${esc(c?.aliases.join('，')||'')}" placeholder="多个别名以逗号分隔"></label></div><label>人物简介<textarea name="description" rows="2" placeholder="身份、性格与故事关系">${val('description')}</textarea></label><label>固定外貌<textarea name="appearance" required rows="3" placeholder="年龄、脸型、发型、眼睛及可识别特征">${val('appearance')}</textarea></label><div class="field-grid"><label>固定服装<textarea name="wardrobe" rows="2" placeholder="服装颜色、材质、配饰">${val('wardrobe')}</textarea></label><label>声音设定<textarea name="voice" rows="2" placeholder="声线、语速、情绪特征">${val('voice')}</textarea></label></div><label>角色参考图 URL<input type="text" name="reference_image_url" value="${val('reference_image_url')}" placeholder="https://…"><span class="hint">可填写 /media/ 本地图像或 HTTP(S) 图片地址，修改后会实时预览。新生成图包含正面、侧面、背面三视图。</span></label><div class="field-grid"><label>固定随机种子<input type="number" name="seed" value="${c?.seed??Math.floor(Math.random()*2147483647)}" min="0" max="4294967295" required></label><label class="check-label" style="padding-top:23px"><input type="checkbox" name="locked" ${locked?'checked':''}> 保存后锁定形象</label></div></div></fieldset>${c?`<div class="divider"></div><button type="button" class="btn ghost danger small" style="align-self:flex-start" data-action="delete-character" data-id="${esc(id)}" ${locked?'disabled':''}>删除角色</button>`:''}</form>`,locked?`<div class="modal-footer"><button class="btn" data-action="close-modal">关闭档案</button></div>`:footer('保存角色档案','character-form'),true);
}
function referencePanelHtml(rawUrl, name, variant) {
  const value = String(rawUrl || '').trim(), url = mediaUrl(value);
  const action = url ? `<button type="button" class="btn ghost small" data-action="preview-reference" data-reference-url="${esc(url)}" data-reference-name="${esc(name)}">预览参考图 ↗</button>` : '';
  return `<section class="character-reference character-reference-${variant}" aria-label="${esc(name)}参考图预览"><div class="reference-panel-heading"><span>角色参考图</span>${action}</div>${referenceFrameHtml(value, name, variant)}${variant === 'editor' ? '<p class="reference-panel-hint">新生成图采用正面 / 侧面 / 背面三视图。已有立绘与手动参考图也可查看原图。</p>' : ''}</section>`;
}

function referenceFrameHtml(rawUrl, name, variant) {
  const value = String(rawUrl || '').trim(), url = mediaUrl(value);
  if (!url) return `<div class="reference-image-frame reference-image-${variant}" data-image-state="empty"><div class="reference-image-feedback" role="status"><span class="reference-placeholder-icon" aria-hidden="true">▧</span><span>${value ? '参考图地址无效' : '尚未设置参考图'}</span><small>${value ? '请使用 /media/ 本地图片路径或有效的 HTTP(S) 图片地址。' : '填写图片地址后会在这里预览，或保存角色后生成三视图。'}</small></div></div>`;
  const image = `<img class="reference-image" data-reference-image src="${esc(url)}" alt="${esc(name)}完整参考图" referrerpolicy="no-referrer" ${variant === 'card' ? 'loading="lazy"' : 'loading="eager"'}>`;
  return `<div class="reference-image-frame reference-image-${variant}" data-reference-frame data-image-state="loading">${variant === 'viewer' ? `<div class="reference-image-open">${image}</div>` : `<button type="button" class="reference-image-open" data-action="preview-reference" data-reference-url="${esc(url)}" data-reference-name="${esc(name)}" aria-label="预览${esc(name)}完整参考图">${image}</button>`}<div class="reference-image-feedback" role="status"><span>正在载入参考图…</span></div></div>`;
}

function updateCharacterReferencePreview(form) {
  if (!form?.isConnected || $('#character-form', modal) !== form) return;
  const container = $('#character-reference-preview', form);
  if (!container) return;
  const value = $('[name=reference_image_url]', form)?.value || '';
  const name = $('[name=name]', form)?.value.trim() || '角色';
  container.innerHTML = referencePanelHtml(value, name, 'editor');
}

function scheduleCharacterReferencePreview(form) {
  clearTimeout(characterPreviewTimer);
  characterPreviewTimer = setTimeout(() => updateCharacterReferencePreview(form), 250);
}

function openReferenceViewer(rawUrl, name) {
  const url = mediaUrl(String(rawUrl || '').trim());
  if (!url) { toast('参考图地址无效，请先填写有效的图片地址。', 'error'); return; }
  if (!referenceViewer) {
    referenceViewer = document.createElement('dialog');
    referenceViewer.id = 'reference-viewer';
    referenceViewer.className = 'reference-viewer';
    referenceViewer.setAttribute('aria-labelledby', 'reference-viewer-title');
    referenceViewer.addEventListener('click', event => {
      if (event.target !== referenceViewer) return;
      const rect = referenceViewer.getBoundingClientRect();
      if (event.clientX < rect.left || event.clientX > rect.right || event.clientY < rect.top || event.clientY > rect.bottom) closeReferenceViewer();
    });
    document.body.appendChild(referenceViewer);
  }
  referenceViewer.innerHTML = `<div class="modal-header"><div><h2 id="reference-viewer-title">${esc(name || '角色')} · 参考图</h2><p>完整图片预览，保留原始比例。</p></div><button type="button" class="btn ghost icon" data-action="close-reference-viewer" aria-label="关闭参考图预览">×</button></div><div class="reference-viewer-body">${referenceFrameHtml(url, name || '角色', 'viewer')}</div><div class="reference-viewer-footer"><span class="muted">可按 Esc 返回，编辑内容会保留。</span><button type="button" class="btn primary small" data-action="close-reference-viewer">返回</button></div>`;
  if (!referenceViewer.open) referenceViewer.showModal();
}

function closeReferenceViewer() {
  if (referenceViewer?.open) referenceViewer.close();
}

function updateReferenceImageState(image, failed = false) {
  const frame = image.closest('[data-reference-frame]');
  if (!frame) return;
  frame.dataset.imageState = failed ? 'error' : 'ready';
  const feedback = $('.reference-image-feedback', frame);
  if (feedback) feedback.innerHTML = failed ? '<span>参考图无法载入</span><small>请检查图片地址或本地文件后重试。</small><button type="button" class="btn small" data-action="retry-reference">重新载入</button>' : '<span>参考图已载入</span>';
}

function retryReferenceImage(button) {
  const frame = button.closest('[data-reference-frame]'), image = frame && $('[data-reference-image]', frame);
  if (!image) return;
  frame.dataset.imageState = 'loading';
  $('.reference-image-feedback', frame).innerHTML = '<span>正在重新载入参考图…</span>';
  const replacement = image.cloneNode();
  replacement.loading = 'eager';
  image.replaceWith(replacement);
}

function providerDialog(id, kind='text') {
  const p=state.providers.find(v=>v.id===id);
  const config=p?.config && Object.keys(p.config).length?JSON.stringify(p.config,null,2):'';
  openModal(p?'配置模型连接':'添加模型连接','使用服务商提供的接口地址、模型名称与密钥。',`<form id="provider-form" data-form="provider" data-id="${esc(id||'')}" class="modal-body form-stack"><div id="form-error"></div><div class="field-grid"><label>连接名称<input name="name" required maxlength="100" value="${esc(p?.name||'')}" placeholder="例如：我的文本模型"></label><label>模型类型<select name="kind" id="provider-kind">${[['text','文本模型'],['image','图像模型'],['video','视频模型']].map(([v,t])=>`<option value="${v}" ${(p?.kind||kind)===v?'selected':''}>${t}</option>`).join('')}</select></label></div><label><span id="provider-base-label">Base URL</span><input name="base_url" type="url" required value="${esc(p?.base_url||'')}" placeholder="https://your-provider.example/v1"><span class="hint" id="provider-base-hint">填写 API 基础地址，例如 https://example.com/v1；支持本地模型服务。</span></label>${providerVideoRequestFields(p)}${providerModelFields(p)}${providerImageRequestFields()}${providerTextRequestFields()}<label class="check-label"><input type="checkbox" name="enabled" ${p?.enabled===false?'':'checked'}> 启用此模型连接</label><details class="advanced-config" ${config?'open':''}><summary>高级配置 · 请求超时、参考图与视频模板</summary><label><span class="dim">JSON 配置（可选）</span><textarea name="config" id="provider-config" spellcheck="false" placeholder="${esc(providerPlaceholder(p?.kind||kind))}">${esc(config)}</textarea></label><div id="provider-json-help" class="config-help" style="margin-top:10px">图像参考：<code>"reference_mode":"edits"</code> 使用 images/edits；<code>"images"</code> 使用服务商的 reference_images 字段。视频可配置 <code>video_path</code>、<code>poll_path</code> 与 <code>request_template</code>。同步接口返回成片时，用 <code>url_pointer</code> 指定视频字段，<code>timeout_seconds</code> 设置等待秒数（30–3600），<code>media_base_url</code> 设置相对视频地址的下载服务器；无需轮询。模板变量使用 <code>{{prompt}}</code>、<code>{{model}}</code>、<code>{{image_url}}</code>、<code>{{duration}}</code>、<code>{{aspect_ratio}}</code>。人物视频须配置 <code>reference_mode: images</code>，模板传递 <code>{{reference_images}}</code>。仅接受提示词的文生视频接口可用于空镜，无法传入人物参考图。字段映射使用 JSON Pointer，如 <code>"url_pointer":"/output/video_url"</code>。</div></details>${p?`<div class="divider"></div><button type="button" class="btn small ghost danger" style="align-self:flex-start" data-action="delete-provider" data-id="${esc(id)}">删除此连接</button>`:''}</form>`,footer('保存连接','provider-form'),true);
  syncProviderTextSettings($('#provider-form', modal));
  syncProviderImageSettings($('#provider-form', modal));
  syncProviderVideoSettings($('#provider-form', modal));
}
function providerImageRequestFields() {
  return `<div id="provider-image-settings" class="form-stack"><label>图像参考方式<select id="provider-image-reference-mode" name="image_reference_mode"><option value="none">未启用 · 仅文生图或空镜</option><option value="edits">标准图片编辑 · 上传参考图（images/edits）</option><option value="images">自定义网关 · reference_images 字段</option></select><span class="hint">生成人物分镜需要传入角色参考图。标准图片编辑会上传图片文件；自定义网关方式需服务商明确支持 reference_images。请按服务商能力选择。</span></label><p id="provider-image-settings-status" class="model-list-status error" role="status" aria-live="polite" hidden></p></div>`;
}
function syncProviderImageSettings(form) {
  if (!form) return;
  const panel = $('#provider-image-settings', form), select = $('[name=image_reference_mode]', form), status = $('#provider-image-settings-status', form);
  const isImage = $('[name=kind]', form).value === 'image';
  panel.hidden = !isImage;
  select.disabled = !isImage;
  if (!isImage) return;
  try {
    const config = parseProviderConfig(form), mode = config.reference_mode === undefined ? 'none' : config.reference_mode;
    if (!['none', 'edits', 'images'].includes(mode)) throw new Error('reference_mode 只能为 none、edits 或 images。');
    select.value = mode;
    status.hidden = true;
  } catch (error) {
    select.disabled = true;
    status.textContent = `${error.message} 请先修正下方高级 JSON，再选择图像参考方式。`;
    status.hidden = false;
  }
}
function updateProviderImageSettings(form) {
  if ($('[name=kind]', form).value !== 'image') return;
  const config = parseProviderConfig(form);
  config.reference_mode = $('[name=image_reference_mode]', form).value;
  $('[name=config]', form).value = JSON.stringify(config, null, 2);
  syncProviderImageSettings(form);
}
function providerVideoRequestFields(provider) {
  return `<label id="provider-video-protocol-field">视频接口协议<select id="provider-video-protocol" name="video_protocol"><option value="json">通用 JSON 兼容接口</option><option value="gradio_h3" ${provider?.config?.protocol==='gradio_h3'?'selected':''}>MiniMax-H3（Gradio）</option></select></label><div id="provider-video-reference-settings" class="form-stack"><label>人物参考图<select id="provider-video-reference-mode" name="video_reference_mode"><option value="none">未启用 · 仅生成无人物空镜</option><option value="images">传递角色参考图 · 服务商需支持 reference_images</option><option value="first_frame">分镜首帧 · 将分镜图作为唯一参考</option></select><span class="hint">通用视频接口生成人物镜头时需要参考图。角色参考图方式会传入各人物的参考图；分镜首帧方式只传一张完整分镜图，适合仅支持单图的 API。自定义请求模板必须包含 {{reference_images}}。仅支持文字描述的接口无法保证人物一致性。使用 Gradio 服务时选择 MiniMax-H3（Gradio）协议，以分镜图作为首帧；提供兼容 API 的 H3 服务保持通用 JSON 协议。</span></label><p id="provider-video-reference-status" class="model-list-status error" role="status" aria-live="polite" hidden></p></div><div id="provider-gradio-settings" class="form-stack" hidden><label>Gradio 用户名<input id="provider-gradio-username" name="gradio_username" maxlength="200" value="${esc(provider?.config?.gradio_username||'')}" autocomplete="username"></label><label>等待生成的最长时间（秒）<input id="provider-gradio-timeout" name="gradio_timeout_seconds" type="number" min="30" max="3600" step="1" value="1800"><span class="hint">30–3600 秒，默认等待 1800 秒；与高级 JSON 的 timeout_seconds 同步。</span></label><label class="gradio-file-import">导入 connection.json<input id="provider-gradio-file" type="file" accept=".json,application/json"><span class="hint">仅在本机读取 JSON 的 url、username、password 字段（也支持全大写字段名），填入表单后再保存。密码不会写入高级 JSON。</span></label><p id="provider-gradio-import-status" class="model-list-status" role="status" aria-live="polite" hidden></p><div class="config-help">使用 MiniMax-H3 的 Gradio 服务根地址，不是 Kaggle 代码编辑页，无需添加 /v1。人物镜头先用角色三视图生成分镜图，再把分镜图作为视频首帧；空镜有分镜图时使用图生视频，没有分镜图时使用文生视频。单张首帧只能辅助保持角色外观，不能保证完全一致。<br>固定输出 512 × 512、124 帧、24 fps，约 5.17 秒，带音频，20 步；不支持自定义尺寸、时长或随机种子。合成时按作品画幅裁切，并按镜头设定时长裁切或补足。测试连接只登录并读取接口信息，不生成视频。</div><p id="provider-gradio-status" class="model-list-status error" role="status" aria-live="polite" hidden></p></div>`;
}
function providerIsGradio(form) {
  return $('[name=kind]',form)?.value==='video'&&$('[name=video_protocol]',form)?.value==='gradio_h3';
}
function syncProviderVideoSettings(form) {
  if(!form)return;
  const video=$('[name=kind]',form).value==='video', selector=$('#provider-video-protocol',form);
  $('#provider-video-protocol-field',form).hidden=!video;selector.disabled=!video;
  let config;
  try {config=parseProviderConfig(form);} catch {config=null;}
  if(config) {
    selector.value=config.protocol==='gradio_h3'?'gradio_h3':'json';
    if(config.protocol==='gradio_h3') {
      $('[name=gradio_username]',form).value=config.gradio_username||'';
      $('[name=gradio_timeout_seconds]',form).value=config.timeout_seconds??1800;
    }
  }
  const h3=providerIsGradio(form), original=state.providers.find(p=>p.id===form.dataset.id), model=$('[name=model]',form);
  const referencePanel=$('#provider-video-reference-settings',form), referenceSelect=$('[name=video_reference_mode]',form), referenceStatus=$('#provider-video-reference-status',form);
  referencePanel.hidden=!video||h3;referenceSelect.disabled=!video||h3;
  referenceStatus.hidden=true;
  if(video&&!h3) {
    const mode=config?.reference_mode===undefined?'none':config.reference_mode;
    if(!config||!['none','images','first_frame'].includes(mode)) {
      referenceSelect.disabled=true;referenceStatus.hidden=false;
      referenceStatus.textContent=config?'视频人物参考图仅支持 none、images 或 first_frame，请先修正下方高级 JSON。':'高级配置不是有效的 JSON 对象，请先修正后再选择人物参考图方式。';
    }else referenceSelect.value=mode;
  }
  $('#provider-gradio-settings',form).hidden=!h3;
  $('#provider-gradio-settings',form).querySelectorAll('input').forEach(input=>{input.disabled=!h3;});
  $('[name=gradio_username]',form).required=h3;$('[name=gradio_timeout_seconds]',form).required=h3;
  $('#provider-model-picker',form).hidden=h3;$('#provider-model-label',form).hidden=h3;
  $('#provider-json-help',form).hidden=h3;
  $('[data-action=fetch-models]',form).disabled=h3;
  if(h3) {
    cancelProviderModelLookup();
    if(model.value!=='MiniMax-H3') {form.dataset.jsonModel=model.value;model.value='MiniMax-H3';}
  }else if(form.dataset.jsonModel!==undefined) {model.value=form.dataset.jsonModel;delete form.dataset.jsonModel;}
  model.readOnly=h3;
  $('#provider-base-label',form).textContent=h3?'Gradio 服务根 URL':'Base URL';
  $('[name=base_url]',form).placeholder=h3?'https://your-gradio-service.example':'https://your-provider.example/v1';
  $('#provider-base-hint',form).textContent=h3?'填写 Gradio 服务主页根地址，保持原路径；不要填写 Kaggle 编辑页，不要添加 /v1。':'填写 API 基础地址，例如 https://example.com/v1；支持本地模型服务。';
  $('#provider-key-label',form).textContent=h3?'Gradio 登录密码':'API Key';
  const key=$('[name=api_key]',form);
  key.placeholder=original?.has_api_key?(h3?'已保存密码，留空保持原值':'已保存密钥，留空保持原值'):(h3?'填写 Gradio 登录密码':'填写 API Key，本地无鉴权服务可留空');
  key.required=h3&&!original?.has_api_key;
  $('#provider-key-hint',form).textContent=h3?'密码仅保存在本机，保存后不会回显。已有密码可留空保留；更换服务地址或协议时必须重新填写。密码中的空格会原样保存。':`密钥仅提交到本地服务，保存后不会回显。${original?.has_api_key?'更换服务地址或协议时必须重新填写。':''}`;
  if(h3&&config) {
    const status=$('#provider-gradio-status',form), timeout=$('[name=gradio_timeout_seconds]',form);
    status.hidden=timeout.checkValidity();
    status.textContent=status.hidden?'':'timeout_seconds 需要为 30–3600 的整数，请修正高级 JSON 或等待时限。';
  }
}
function updateProviderVideoSettings(form) {
  const config=parseProviderConfig(form), selector=$('[name=video_protocol]',form);
  if(providerIsGradio(form)) {
    const timeout=$('[name=gradio_timeout_seconds]',form);
    if(!timeout.checkValidity())return;
    config.protocol='gradio_h3';config.gradio_username=$('[name=gradio_username]',form).value.trim();config.timeout_seconds=Number(timeout.value);
  }else if(selector.value==='json') {
    delete config.protocol;delete config.gradio_username;
  }
  $('[name=config]',form).value=JSON.stringify(config,null,2);
  syncProviderVideoSettings(form);
}
function updateProviderVideoReferenceSettings(form) {
  if($('[name=kind]',form).value!=='video'||providerIsGradio(form))return;
  const config=parseProviderConfig(form);
  config.reference_mode=$('[name=video_reference_mode]',form).value;
  $('[name=config]',form).value=JSON.stringify(config,null,2);
  syncProviderVideoSettings(form);
}
function validateGradioUrl(value) {
  let url;
  try {url=new URL(value);}catch {throw new Error('请填写有效的 Gradio HTTP(S) 服务根地址。');}
  if(!['http:','https:'].includes(url.protocol)||url.username||url.password)throw new Error('请填写不含登录凭据的 HTTP(S) 服务根地址。');
  if(url.hostname==='kaggle.com'||url.hostname.endsWith('.kaggle.com'))throw new Error('这是 Kaggle 网页地址，请改用运行中的 Gradio 服务根地址。');
  return value;
}
async function importGradioConnection(file,form) {
  if(!file)return;
  if(file.size>64*1024)throw new Error('connection.json 不能超过 64 KB。');
  let data;
  try {data=JSON.parse(await file.text());}catch {throw new Error('连接文件不是有效的 JSON。');}
  if(!data||typeof data!=='object'||Array.isArray(data))throw new Error('连接文件需要是包含 url、username、password 的 JSON 对象。');
  const fields={};
  for(const name of ['url','username','password']) {
    const keys=Object.keys(data).filter(key=>key.toLowerCase()===name);
    if(keys.length!==1||typeof data[keys[0]]!=='string')throw new Error('连接文件必须各包含一个字符串字段：url、username、password（支持大写）。');
    fields[name]=data[keys[0]];
  }
  const base=validateGradioUrl(fields.url.trim()), username=fields.username.trim();
  if(!username||username.length>200||!fields.password.length)throw new Error('用户名和密码不能为空，用户名不能超过 200 字。');
  if(!form.isConnected||$('#provider-form',modal)!==form)return;
  $('[name=base_url]',form).value=base;$('[name=gradio_username]',form).value=username;$('[name=api_key]',form).value=fields.password;
  updateProviderVideoSettings(form);invalidateProviderModelsIfChanged(form);$('[data-action=fetch-models]',form).disabled=true;
  const status=$('#provider-gradio-import-status',form);status.textContent='已从本机文件填入服务地址和登录信息，请检查后保存连接。';status.className='model-list-status success';status.hidden=false;
  syncProviderVideoSettings(form);
}

function providerTextRequestFields() {
  return `<div id="provider-text-settings" class="form-stack"><label class="check-label"><input type="checkbox" name="text_stream" checked> 使用流式接收文本（推荐）</label><div class="field-grid"><label>单次请求时限（秒）<input name="text_timeout_seconds" type="number" min="30" max="1800" step="1" value="600" required><span class="hint">30–1800 秒，默认 600 秒。</span></label><label>网关错误后额外重试<select name="text_max_retries"><option value="0">不自动重试</option><option value="1" selected>重试 1 次</option><option value="2">重试 2 次</option></select><span class="hint">只针对短暂的 502 / 503 / 504 错误。</span></label></div><p class="config-help">流式可减少网关等待完整响应导致的 504，网关仍需允许长连接。自动重试可能重复计费。以上选项与高级 JSON 双向同步。</p><p id="provider-text-settings-status" class="model-list-status" role="status" aria-live="polite" hidden></p></div>`;
}
function parseProviderConfig(form) {
  const text = $('[name=config]', form).value.trim();
  let config = {};
  if (text) {
    try { config = JSON.parse(text); }
    catch { throw new Error('高级配置不是有效 JSON，请检查逗号与引号。'); }
    if (!config || typeof config !== 'object' || Array.isArray(config)) throw new Error('高级配置需要是 JSON 对象。');
  }
  return config;
}
function validateProviderTextConfig(config) {
  if ('stream' in config && typeof config.stream !== 'boolean') throw new Error('stream 必须是 true 或 false。');
  if ('timeout_seconds' in config && (!Number.isInteger(config.timeout_seconds) || config.timeout_seconds < 30 || config.timeout_seconds > 1800)) throw new Error('timeout_seconds 必须是 30–1800 的整数。');
  if ('max_retries' in config && (!Number.isInteger(config.max_retries) || config.max_retries < 0 || config.max_retries > 2)) throw new Error('max_retries 必须是 0–2 的整数。');
}
function syncProviderTextSettings(form) {
  if (!form) return;
  const panel = $('#provider-text-settings', form), status = $('#provider-text-settings-status', form);
  const isText = $('[name=kind]', form).value === 'text';
  panel.hidden = !isText;
  const inputs = [...panel.querySelectorAll('input,select')];
  inputs.forEach(input => { input.disabled = !isText; });
  if (!isText) return;
  try {
    const config = parseProviderConfig(form);
    validateProviderTextConfig(config);
    $('[name=text_stream]', form).checked = config.stream ?? true;
    $('[name=text_timeout_seconds]', form).value = config.timeout_seconds ?? 600;
    $('[name=text_max_retries]', form).value = config.max_retries ?? 1;
    status.hidden = true;
  } catch (error) {
    inputs.forEach(input => { input.disabled = true; });
    status.textContent = `${error.message} 请先修正下方高级 JSON，再调整请求选项。`;
    status.className = 'model-list-status error';
    status.hidden = false;
  }
}
function updateProviderTextSettings(form) {
  if ($('[name=kind]', form).value !== 'text') return;
  const timeout = $('[name=text_timeout_seconds]', form);
  if (!timeout.checkValidity()) return;
  try {
    const config = parseProviderConfig(form);
    config.stream = $('[name=text_stream]', form).checked;
    config.timeout_seconds = Number(timeout.value);
    config.max_retries = Number($('[name=text_max_retries]', form).value);
    validateProviderTextConfig(config);
    $('[name=config]', form).value = JSON.stringify(config, null, 2);
    $('#provider-text-settings-status', form).hidden = true;
  } catch (error) {
    const status = $('#provider-text-settings-status', form);
    status.textContent = error.message;
    status.className = 'model-list-status error';
    status.hidden = false;
  }
}
function providerModelFields(provider) {
  return `<label><span id="provider-key-label">API Key</span><input id="provider-api-key" name="api_key" type="password" autocomplete="new-password" placeholder="${provider?.has_api_key?'已保存密钥，留空保持原值':'填写 API Key，本地无鉴权服务可留空'}"><span class="hint" id="provider-key-hint">密钥仅提交到你的本地 Rust 服务，不会在页面回显。${provider?.has_api_key?'更换服务地址后，请重新填写密钥。':''}</span></label><div class="model-picker" id="provider-model-picker"><div class="row between wrap"><span class="model-picker-title">服务商模型列表</span><button type="button" class="btn small" data-action="fetch-models">读取模型列表</button></div><p id="provider-model-status" class="model-list-status" role="status" aria-live="polite">填写地址和密钥后，可读取模型列表；也可直接填写下方模型名称。</p><label id="provider-model-options" hidden>可用模型<select id="provider-model-select" aria-label="可用模型列表"><option value="">请选择模型</option></select></label></div><label id="provider-model-label">模型名称 / 自定义模型<input name="model" required value="${esc(provider?.model||'')}" placeholder="从列表选择，或手动填写模型 ID" maxlength="200"><span class="hint">选择列表模型后自动填入；列表中没有的模型也可手动填写。</span></label>`;
}

function cancelProviderModelLookup() {
  if (!providerModelRequest) return;
  const request = providerModelRequest;
  providerModelRequest = null;
  request.controller.abort();
}

function providerModelStatus(form, message, kind = '') {
  const status = $('#provider-model-status', form);
  if (!status) return;
  status.textContent = message;
  status.className = `model-list-status ${kind}`;
}

function rememberProviderModelSource(form) {
  const source = { baseUrl: $('[name=base_url]', form).value.trim(), apiKey: $('[name=api_key]', form).value.trim() };
  providerModelSources.set(form, source);
  return source;
}

function invalidateProviderModelsIfChanged(form) {
  if (!form?.isConnected || $('#provider-form', modal) !== form) return;
  const previous = providerModelSources.get(form);
  const baseUrl = $('[name=base_url]', form).value.trim(), apiKey = $('[name=api_key]', form).value.trim();
  if (previous && previous.baseUrl === baseUrl && previous.apiKey === apiKey) return;
  resetProviderModelList(form, '地址或密钥已变更，请重新读取模型列表；已填写的模型名称会保留。');
}

function resetProviderModelList(form, message) {
  if (!form?.isConnected) return;
  cancelProviderModelLookup();
  rememberProviderModelSource(form);
  const options = $('#provider-model-options', form);
  const select = $('#provider-model-select', form);
  if (options) options.hidden = true;
  if (select) select.innerHTML = '<option value="">请选择模型</option>';
  const button = $('[data-action=fetch-models]', form);
  if (button) { button.disabled = providerIsGradio(form); button.textContent = '读取模型列表'; }
  providerModelStatus(form, message);
}

async function fetchProviderModels(button) {
  const form = button.closest('#provider-form');
  if (!form) return;
  if(providerIsGradio(form))throw new Error('MiniMax-H3 使用固定模型，无需读取 /models。保存后可测试 Gradio 登录与接口发现。');
  const baseInput = $('[name=base_url]', form), keyInput = $('[name=api_key]', form);
  const baseUrl = baseInput.value.trim(), apiKey = keyInput.value.trim();
  resetProviderModelList(form, '正在从服务商读取模型列表…');
  try {
    const url = new URL(baseUrl);
    if (!['http:', 'https:'].includes(url.protocol)) throw new Error('protocol');
  } catch {
    providerModelStatus(form, '请先填写有效的 HTTP 或 HTTPS Base URL。', 'error');
    baseInput.focus();
    return;
  }
  const request = { form, baseUrl, apiKey, controller: new AbortController() };
  providerModelRequest = request;
  button.disabled = true;
  button.textContent = '正在读取…';
  providerModelStatus(form, '正在从服务商读取模型列表…', 'loading');
  const isCurrent = () => providerModelRequest === request && modal.open && form.isConnected && $('#provider-form', modal) === form && baseInput.value.trim() === baseUrl && keyInput.value.trim() === apiKey;
  try {
    const body = { base_url: baseUrl };
    if (form.dataset.id) body.id = form.dataset.id;
    if (apiKey) body.api_key = apiKey;
    const response = await api('/api/providers/models', { method: 'POST', body: JSON.stringify(body), signal: request.controller.signal });
    if (!isCurrent()) return;
    if (!Array.isArray(response?.models)) throw new Error('模型列表响应格式不正确，请检查服务商接口。');
    const models = [...new Map(response.models.filter(model => model && typeof model.id === 'string' && model.id.trim()).map(model => [model.id, model])).values()].sort((a, b) => a.id.localeCompare(b.id));
    if (!models.length) {
      providerModelStatus(form, '服务商没有返回可用模型，你仍可手动填写模型名称。');
      return;
    }
    const select = $('#provider-model-select', form);
    select.innerHTML = '<option value="">请选择模型</option>' + models.map(model => `<option value="${esc(model.id)}">${esc(model.id)}${typeof model.owned_by === 'string' && model.owned_by ? ` · ${esc(model.owned_by)}` : ''}</option>`).join('');
    const currentModel = $('[name=model]', form).value;
    select.value = models.some(model => model.id === currentModel) ? currentModel : '';
    $('#provider-model-options', form).hidden = false;
    providerModelStatus(form, `已读取 ${models.length} 个模型。请选择适合当前用途的模型，或保留下方自定义名称。`, 'success');
  } catch (error) {
    if (isCurrent() && error.name !== 'AbortError') providerModelStatus(form, `读取失败：${error.message} 仍可手动填写模型名称。`, 'error');
  } finally {
    if (isCurrent()) {
      providerModelRequest = null;
      button.disabled = false;
      button.textContent = '读取模型列表';
    }
  }
}

function providerPlaceholder(kind) {
  if(kind==='image') return JSON.stringify({reference_mode:'edits',supports_seed:false,extra_body:{}},null,2);
  if(kind==='video') return JSON.stringify({reference_mode:'images',video_path:'/videos',poll_path:'/videos/{id}',request_template:{model:'{{model}}',prompt:'{{prompt}}',image_url:'{{image_url}}',reference_images:'{{reference_images}}',duration:'{{duration}}',aspect_ratio:'{{aspect_ratio}}'},id_pointer:'/id',status_pointer:'/status',url_pointer:'/video_url',success_statuses:['completed','succeeded'],failure_statuses:['failed','cancelled'],poll_interval_seconds:5},null,2);
  return JSON.stringify({stream:true,timeout_seconds:600,max_retries:1,extra_body:{temperature:0.6}},null,2);
}
function shotDialog(id) {
  const c=chapter();if(!c)return;
  const shot=c.script?.shots.find(s=>s.id===id), shots=c.script?.shots||[];
  const s=shot||{id:crypto.randomUUID(),number:shots.length+1,description:'',dialogue:'',narration:'',camera:'中景',duration_seconds:5,character_ids:[],image_prompt:'',video_prompt:'',image_url:null,video_url:null};
  openModal(shot?`编辑镜头 ${String(s.number).padStart(2,'0')}`:'添加分镜镜头','修改镜头后会清除该镜头的图像与视频，以及本章合成结果。',`<form id="shot-form" data-form="shot" data-id="${esc(s.id)}" data-new="${!shot}" class="modal-body form-stack"><div id="form-error"></div><div class="field-grid"><label>运镜 / 景别<input name="camera" value="${esc(s.camera)}" required maxlength="200"></label><label>时长（秒）<input name="duration_seconds" type="number" value="${s.duration_seconds}" min="1" max="30" required></label></div><label>画面描述<textarea name="description" rows="3" required>${esc(s.description)}</textarea></label><div class="field-grid"><label>角色对白<textarea name="dialogue" rows="3">${esc(s.dialogue)}</textarea></label><label>旁白<textarea name="narration" rows="3">${esc(s.narration)}</textarea></label></div><label>出场角色</label><div class="checkbox-list">${characters().length?characters().map(v=>`<label class="check-label"><input type="checkbox" name="character_ids" value="${esc(v.id)}" ${s.character_ids.includes(v.id)?'checked':''}> ${esc(v.name)}</label>`).join(''):'<span class="dim" style="font-size:11px">还没有角色，本镜头将作为空镜。</span>'}</div><label>图像提示词<textarea name="image_prompt" rows="3" required>${esc(s.image_prompt)}</textarea></label><label>视频提示词<textarea name="video_prompt" rows="3" required>${esc(s.video_prompt)}</textarea></label>${shot?`<button type="button" class="btn small ghost danger" data-action="delete-shot" data-id="${esc(s.id)}" style="align-self:flex-start">删除这个镜头</button>`:''}</form>`,footer('保存镜头','shot-form'),true);
}
function generationDialog(kind,{chapterId,shotId,characterId}={}) {
  if(['novel_outline','novel_chapter'].includes(kind)) {novelGenerationDialog(kind,chapterId);return;}
  if(!project()) {toast('先导入小说，开始一个作品。');return;}
  const c=chapter(),requiresChapter=!['characters','portrait'].includes(kind);
  chapterId=chapterId||c?.id;
  if(requiresChapter&&!chapterId)throw new Error('作品尚无章节，请先导入小说。');
  const providerKind=['characters','script'].includes(kind)?'text':['portrait','images'].includes(kind)?'image':'video';
  const providers=state.providers.filter(p=>p.kind===providerKind&&p.enabled);
  if(kind!=='compose'&&!providers.length) {state.view='models';render();toast(`先添加并启用${providerKind==='text'?'文本':providerKind==='image'?'图像':'视频'}模型连接。`);providerDialog(null,providerKind);return;}
  const cast=characters();
  if(kind==='script'&&(!cast.length||cast.some(v=>!v.locked))) {state.view='characters';render();toast('请先建立角色档案、添加参考图并锁定所有角色。');return;}
  const currentChar=cast.find(v=>v.id===characterId);
  if(kind==='portrait'&&currentChar?.locked)throw new Error('请先解锁角色，再重新生成参考图。');
  const scope=kind==='characters'?'分析作品全文，补充未存在的角色档案。已锁定的角色设定会保留。':kind==='portrait'?`生成「${currentChar?.name||'角色'}」的全身三视图：同一张图呈现正面、侧面和背面。完成后预览确认，再锁定档案。`:kind==='compose'?'将本章已有视频片段按分镜顺序合并，需要本机安装 FFmpeg。':shotId?'只生成当前镜头，已完成的媒体会保留；修改分镜后可重新生成。':kind==='script'?'将本章原文改编为分镜脚本。重新生成会替换已有分镜及媒体。':`生成「${c?.title||'当前章节'}」中尚未完成的${kind==='images'?'分镜画面':'视频片段'}，已完成的媒体会保留。这可能产生多次模型调用。`;
  openModal(labels[kind],kind==='compose'?'本地视频合成':'使用你配置的第三方模型完成生成。',`<form id="generate-form" data-form="generate" data-kind="${esc(kind)}" data-chapter="${esc(chapterId||'')}" data-shot="${esc(shotId||'')}" data-character="${esc(characterId||'')}" class="modal-body form-stack"><div id="form-error"></div><div class="notice">${esc(scope)}</div>${kind==='compose'?'':`<label>使用模型<select name="provider_id">${providers.map(p=>`<option value="${esc(p.id)}">${esc(p.name)} · ${esc(p.model)}</option>`).join('')}</select></label>`}${kind==='videos'?'<div id="video-provider-note" class="notice" role="status" hidden></div>':''}<p class="muted" style="font-size:11px;line-height:1.8">${kind==='compose'?'合成结果会保存在本地，可在“短剧成片”中预览与下载。':'任务按加入顺序排队执行，可继续添加其他生成任务。在“生成任务”可查看全局排队位次、取消或重试。调用费用由你接入的模型服务商收取。'}</p></form>`,footer(kind==='compose'?'开始合成':'开始生成','generate-form'));
  if(kind==='videos')syncVideoGenerationHint($('#generate-form',modal));
}

function syncVideoGenerationHint(form) {
  const note=$('#video-provider-note',form);if(!note)return;
  const provider=state.providers.find(p=>p.id===$('[name=provider_id]',form)?.value);
  const h3=provider?.config?.protocol==='gradio_h3', firstFrame=provider?.config?.reference_mode==='first_frame';note.hidden=!h3&&!firstFrame;
  if(!h3&&!firstFrame)return;
  const c=chapters().find(v=>v.id===form.dataset.chapter), shots=(c?.script?.shots||[]).filter(s=>!form.dataset.shot||s.id===form.dataset.shot);
  const missing=shots.filter(s=>(!h3||s.character_ids.length)&&!s.image_url).length;
  if(!h3) {note.textContent=`此 API 使用分镜画面作为唯一参考图，不会逐人物上传三视图。请先用锁定的角色参考图生成分镜画面，再生成视频。单张首帧只能辅助保持人物和场景特征，不能保证完全一致。${missing?`所选镜头中有 ${missing} 个镜头缺少分镜图，需先生成画面。`:''}`;return;}
  note.textContent=`MiniMax-H3 固定生成 512 × 512、124 帧 / 24 fps（约 5.17 秒）、带音频、20 步视频；忽略镜头的尺寸、时长和随机种子。合成时按作品画幅裁切，并按镜头设定时长裁切或补足。人物镜头使用分镜图作为单一首帧，请先用角色三视图生成分镜图；空镜无分镜图时使用文生视频。首帧只能辅助保持人物外观，不能保证角色完全一致。${missing?`所选镜头中有 ${missing} 个人物镜头缺少分镜图，需先生成画面。`:''}`;
}

async function download(path,filename) {
  const response=await fetch(path);
  if(!response.ok) {const data=await response.json().catch(()=>({}));throw new Error(data.error||'导出失败。');}
  const url=URL.createObjectURL(await response.blob());
  const a=document.createElement('a');a.href=url;a.download=filename;document.body.appendChild(a);a.click();a.remove();setTimeout(()=>URL.revokeObjectURL(url),1000);
}

async function action(name,button) {
  const id=button?.dataset.id;
  if(name==='close-modal'){closeModal();return;}
  if(name==='close-reference-viewer'){closeReferenceViewer();return;}
  if(name==='retry-reference'){retryReferenceImage(button);return;}
  if(name==='preview-reference'){
    const form=button.closest('#character-form');
    if(form){
      clearTimeout(characterPreviewTimer);
      const value=$('[name=reference_image_url]',form)?.value||'', referenceName=$('[name=name]',form)?.value||'角色';
      if(mediaUrl(value.trim())!==button.dataset.referenceUrl){updateCharacterReferencePreview(form);$('[data-action=preview-reference]',$('#character-reference-preview',form))?.focus();}
      openReferenceViewer(value,referenceName);
    }else openReferenceViewer(button.dataset.referenceUrl,button.dataset.referenceName);
    return;
  }
  if(name==='navigate'){state.view=button.dataset.view;state.editingSource=false;if(state.view==='novel')state.chapterId=chapters().find(c=>c.number===state.novelNumber)?.id||null;render();return;}
  if(name==='tab'){state.tab=button.dataset.tab;state.editingSource=false;render();return;}
  if(name==='select-chapter'){state.chapterId=id;state.novelNumber=chapters().find(c=>c.id===id)?.number||state.novelNumber;state.editingSource=false;render();return;}
  if(name==='import'){importDialog();return;}
  if(name==='create-novel'){createNovelDialog();return;}
  if(name==='novel-settings'){novelPlanDialog();return;}
  if(name==='edit-novel-outline'){novelOutlineDialog();return;}
  if(name==='select-novel-chapter'){
    state.novelNumber=Number(button.dataset.number);state.chapterId=chapters().find(c=>c.number===state.novelNumber)?.id||null;state.editingSource=false;render();return;
  }
  if(name==='novel-studio'){
    const c=chapters().find(v=>v.number===state.novelNumber)||writtenChapters().at(-1);
    if(c)state.chapterId=c.id;state.view='studio';state.tab='source';state.editingSource=false;render();return;
  }
  if(name==='novel-rewrite'){
    if(state.editingSource)throw new Error('请先保存或取消当前正文编辑，再添加生成任务。');
    const c=chapters().find(v=>v.id===id);if(!c)throw new Error('该章节已不存在，请刷新后重试。');
    if(pendingNovelJob('novel_chapter',c.number,c.id))throw new Error('本章已有执行或等待任务，请勿重复添加。');
    const later=writtenChapters().some(v=>v.number>c.number);
    confirmDialog('重新生成本章',`确认重新创作「${c.title}」？新正文会替换当前正文，并清除本章的分镜、图片和视频。${later?'本章之后已有正文，后续章节不会自动重写，请自行检查情节衔接。':'其他章节会保留。'}`,()=>novelGenerationDialog('novel_chapter',id));return;
  }
  if(name==='project-settings'){projectDialog();return;}
  if(name==='add-character'){if(!project())throw new Error('请先导入小说。');characterDialog();return;}
  if(name==='edit-character'){characterDialog(id);return;}
  if(name==='portrait-editor'){const form=$('#character-form',modal);if(!form?.reportValidity())return;await submit(form);generationDialog('portrait',{characterId:id});return;}
  if(name==='add-provider'){providerDialog(null,button.dataset.kind||'text');return;}
  if(name==='edit-provider'){providerDialog(id);return;}
  if(name==='fetch-models'){await fetchProviderModels(button);return;}
  if(name==='add-shot'){shotDialog();return;}
  if(name==='edit-shot'){shotDialog(id);return;}
  if(name==='generate'){generationDialog(button.dataset.kind,{chapterId:button.dataset.chapter,shotId:button.dataset.shot,characterId:button.dataset.character});return;}
  if(name==='edit-source'){if(state.view==='novel'&&novelBusy())throw new Error('生成任务进行中，暂时不能编辑正文。');state.editingSource=true;render();$('#chapter-content')?.focus();return;}
  if(name==='cancel-source'){state.editingSource=false;render();return;}
  if(name==='save-source'){
    if(state.view==='novel'&&novelBusy())throw new Error('生成任务进行中，暂时不能保存正文。');
    const content=$('#chapter-content').value;
    if(!content.trim())throw new Error('章节正文不能为空。');
    const title=$('#chapter-title')?.value.trim();
    if(title!==undefined&&!title)throw new Error('章节标题不能为空。');
    const target=state.view==='novel'?chapters().find(c=>c.number===state.novelNumber):chapter();
    if(!target)throw new Error('该章节已不存在，请刷新后重试。');
    await put(`/api/chapters/${target.id}`,{content,...(title!==undefined?{title}:{})});state.editingSource=false;await refresh();toast('章节原文已保存。','success');return;
  }
  if(name==='demo'){
    const result=await post('/api/projects/demo');
    state.projects=await api('/api/projects');await loadProject(result.project?.id||result.id);state.view='studio';state.tab='source';render();toast('示例小说已载入，可直接体验分章与角色管理。','success');return;
  }
  if(name==='reload'){await bootstrap();return;}
  if(name==='refresh'){await refresh();toast('已更新。');return;}
  if(name==='export'){await download(`/api/projects/${project().id}/export`,`${project().title}.json`);return;}
  if(name==='subtitles'){await download(`/api/chapters/${chapter().id}/subtitles`,`${project().title}-${chapter().number}.srt`);return;}
  if(name==='toggle-lock'||name==='unlock-edit'){
    const c=characters().find(v=>v.id===id);
    await put(`/api/characters/${id}`,{locked:!c.locked,version:c.version});await refresh({renderPage:!modal.open});
    if(name==='unlock-edit')characterDialog(id);else{render();toast(c.locked?'角色已解锁。':'角色形象已锁定。','success');}return;
  }
  if(name==='delete-project'){
    const p=project();confirmDialog('删除作品',`确认删除「${p.title}」及其章节、角色和任务记录？此操作无法撤销。`,async()=>{await api(`/api/projects/${p.id}`,{method:'DELETE'});state.detail=null;state.chapterId=null;await refresh();closeModal();toast('作品已删除。');},true);return;
  }
  if(name==='delete-character'){
    const c=characters().find(v=>v.id===id);confirmDialog('删除角色',`确认删除「${c.name}」？已用于分镜的角色可能需要先修改相关镜头。`,async()=>{await api(`/api/characters/${id}`,{method:'DELETE'});closeModal();await refresh();toast('角色已删除。');},true);return;
  }
  if(name==='delete-provider'){
    const p=state.providers.find(v=>v.id===id);confirmDialog('删除模型连接',`确认删除「${p.name}」及其本地保存的密钥？`,async()=>{await api(`/api/providers/${id}`,{method:'DELETE'});closeModal();await refresh();toast('模型连接已删除。');},true);return;
  }
  if(name==='delete-shot'){
    const c=chapter();confirmDialog('删除镜头','确认删除这个镜头及其媒体？本章合成结果也会失效。',async()=>{const script=structuredClone(c.script);script.shots=script.shots.filter(s=>s.id!==id).map((s,i)=>({...s,number:i+1}));await put(`/api/chapters/${c.id}`,{script:script.shots.length?script:null});closeModal();await refresh();toast('镜头已删除。');},true);return;
  }
  if(name==='confirm'){if(confirmCallback)await confirmCallback();return;}
  if(name==='delete-job'){
    const job=state.jobs.find(j=>j.id===id);
    if(!job){await refresh();toast('任务记录已更新。');return;}
    if(job.status==='running'){await refresh();toast('任务正在生成，暂时不能删除。','error');return;}
    const message=`确认删除「${labels[job.kind]||job.kind}」这条任务记录？删除后将失去该记录的重试信息，已生成的图片和视频会保留。${job.status==='queued'?'该任务仍在排队，删除后将从等待队列移除。':''}`;
    confirmDialog('删除任务记录',message,()=>deleteJobRecord(id),true);
    return;
  }
  if(name==='cancel-job'){await post(`/api/jobs/${id}/cancel`);await refresh();toast('任务已请求取消。');return;}
  if(name==='retry-job'){await post(`/api/jobs/${id}/retry`);await refresh();toast('已创建重试任务。','success');schedulePoll();return;}
  if(name==='test-provider'){
    const result=await post(`/api/providers/${id}/test`);toast(result.message||(result.ok?'模型连接成功。':'连接测试失败。'),result.ok?'success':'error');return;
  }
}

async function submit(form) {
  const values=new FormData(form), kind=form.dataset.form;
  const value=(key)=>String(values.get(key)||'').trim();
  if(kind==='novel-create'||kind==='novel-plan'){
    const novel={idea:value('idea'),genre:value('genre'),writing_style:value('writing_style'),chapter_count:Number(value('chapter_count')),target_words:Number(value('target_words')),outline:state.novel?.outline||[]};
    if(!novel.idea)throw new Error('请填写故事思路。');
    if(!Number.isInteger(novel.chapter_count)||novel.chapter_count<1||novel.chapter_count>200)throw new Error('计划章节数需要为 1 至 200 的整数。');
    if(!Number.isInteger(novel.target_words)||novel.target_words<300||novel.target_words>5000)throw new Error('每章目标字数需要为 300 至 5000 的整数。');
    if(kind==='novel-create'){
      novel.outline=[];
      const result=await post('/api/projects',{title:value('title'),author:value('author'),style:value('style'),aspect_ratio:value('aspect_ratio'),novel});
      state.projects=await api('/api/projects');await loadProject(result.project?.id||result.id);state.view='novel';state.editingSource=false;closeModal();render();toast('小说作品已创建，接下来生成章节大纲。','success');
    }else{
      if(novelBusy())throw new Error('请等待本作品的生成任务完成，或先取消任务。');
      await put(`/api/projects/${project().id}/novel`,novel);closeModal();await refresh();toast('小说创作设定已保存。','success');
    }
  } else if(kind==='novel-outline'){
    if(novelBusy())throw new Error('请等待本作品的生成任务完成，或先取消任务。');
    const written=new Set(writtenChapters().map(c=>c.number));
    const outline=state.novel.outline.map(entry=>{
      if(written.has(entry.number))return entry;
      const fields=$(`[data-outline-number="${entry.number}"]`,form);
      return {number:entry.number,title:$('[name=title]',fields).value.trim(),summary:$('[name=summary]',fields).value.trim()};
    });
    if(outline.some(entry=>!entry.title||!entry.summary))throw new Error('每章都需要填写标题和梗概。');
    await put(`/api/projects/${project().id}/novel`,{...state.novel,outline});closeModal();await refresh();toast('章节大纲已保存。','success');
  } else if(kind==='import'){
    const result=await post('/api/projects/import',{title:value('title'),author:value('author'),content:value('content'),style:value('style'),aspect_ratio:value('aspect_ratio')});
    state.projects=await api('/api/projects');await loadProject(result.project?.id||result.id);state.view='studio';state.tab='source';closeModal();render();toast(`已导入 ${chapters().length} 个章节。`,'success');
  } else if(kind==='project'){
    await put(`/api/projects/${project().id}`,{title:value('title'),author:value('author'),description:value('description'),style:value('style'),aspect_ratio:value('aspect_ratio')});closeModal();await refresh();toast('作品设置已保存。','success');
  } else if(kind==='character'){
    const id=form.dataset.id;
    const data={name:value('name'),aliases:value('aliases').split(/[,，;；]/).map(v=>v.trim()).filter(Boolean),description:value('description'),appearance:value('appearance'),voice:value('voice'),wardrobe:value('wardrobe'),reference_image_url:value('reference_image_url')||null,seed:Number(value('seed')),locked:values.has('locked')};
    if(data.locked&&!data.reference_image_url)throw new Error('锁定角色前，请添加参考图；也可以先保存，再生成参考图。');
    if(data.reference_image_url&&!mediaUrl(data.reference_image_url))throw new Error('参考图需要使用有效的 HTTP 或 HTTPS 图片地址。');
    if(id){data.version=characters().find(c=>c.id===id)?.version;await put(`/api/characters/${id}`,data);}else await post(`/api/projects/${project().id}/characters`,data);
    closeModal();await refresh();toast('角色档案已保存。','success');
  } else if(kind==='provider'){
    if(providerIsGradio(form))updateProviderVideoSettings(form);
    const config = parseProviderConfig(form);
    if(config.protocol==='gradio_h3'&&value('kind')!=='video')throw new Error('MiniMax-H3（Gradio）只能用于视频模型连接，请选择视频类型或移除高级配置中的协议。');
    if (value('kind') === 'text') validateProviderTextConfig(config);
    const body={name:value('name'),kind:value('kind'),base_url:value('base_url'),model:value('model'),enabled:values.has('enabled'),config};
    const h3=providerIsGradio(form), original=state.providers.find(p=>p.id===form.dataset.id);
    const key=h3?String(values.get('api_key')??''):value('api_key');
    if(h3) {
      validateGradioUrl(body.base_url);
      if(!value('gradio_username'))throw new Error('请填写 Gradio 用户名。');
      body.model='MiniMax-H3';
      if(!key&&!original?.has_api_key)throw new Error('请填写 Gradio 登录密码。');
    }
    if(original?.has_api_key&&!key&&(original.base_url!==body.base_url||(original.config?.protocol==='gradio_h3')!==h3))throw new Error('更换服务地址或视频协议后，请重新填写登录密码或 API Key。');
    if(form.dataset.id)body.id=form.dataset.id;
    if(key||!form.dataset.id)body.api_key=key;
    await post('/api/providers',body);closeModal();await refresh();toast('模型连接已保存。','success');
  } else if(kind==='shot'){
    const c=chapter();let script=structuredClone(c.script)||{title:c.title,summary:'',shots:[]};
    const id=form.dataset.id, existing=script.shots.find(s=>s.id===id);
    const shot={...(existing||{}),id,number:existing?.number||script.shots.length+1,camera:value('camera'),duration_seconds:Number(value('duration_seconds')),description:value('description'),dialogue:value('dialogue'),narration:value('narration'),character_ids:values.getAll('character_ids'),image_prompt:value('image_prompt'),video_prompt:value('video_prompt'),image_url:null,video_url:null};
    if(existing)script.shots=script.shots.map(s=>s.id===id?shot:s);else script.shots.push(shot);
    await put(`/api/chapters/${c.id}`,{script});closeModal();state.tab='shots';await refresh();toast('分镜已保存。','success');
  } else if(kind==='generate'){
    const data={project_id:project().id,kind:form.dataset.kind};
    if(['novel_outline','novel_chapter'].includes(data.kind)){
      if(state.editingSource)throw new Error('请先保存或取消当前正文编辑，再添加生成任务。');
      const number=Number(form.dataset.novelNumber),target=form.dataset.chapter?chapters().find(c=>c.id===form.dataset.chapter):nextNovelEntry();
      if(data.kind==='novel_chapter'&&(!target||target.number!==number))throw new Error('章节进度已更新，请重新选择要生成的章节。');
      if(data.kind==='novel_chapter')data.chapter_number=number;
      if(pendingNovelJob(data.kind,number,form.dataset.chapter))throw new Error(data.kind==='novel_outline'?'大纲已有执行或等待任务，请勿重复添加。':'本章已有执行或等待任务，请勿重复添加。');
      if(data.kind==='novel_outline'&&writtenChapters().length)throw new Error('已有章节正文，不能重新生成整书大纲。');
    }
    if(form.dataset.chapter&& !['characters','portrait'].includes(data.kind))data.chapter_id=form.dataset.chapter;
    if(form.dataset.character)data.character_id=form.dataset.character;
    if(form.dataset.shot)data.shot_ids=[form.dataset.shot];
    if(value('provider_id'))data.provider_id=value('provider_id');
    await post('/api/jobs',data);
    if(form.dataset.novelNumber)state.novelNumber=Number(form.dataset.novelNumber);
    closeModal();await refresh();toast('生成任务已加入队列。','success');schedulePoll();
  }
}

document.addEventListener('click',async event=>{
  const button=event.target.closest('[data-action]');if(!button||button.disabled)return;
  event.preventDefault();
  const managesDisabled=button.dataset.action==='fetch-models';
  const wasDisabled=button.disabled;if(!managesDisabled)button.disabled=true;
  try{await action(button.dataset.action,button);}catch(e){if(modal.open)formError(e.message);else toast(e.message,'error');}
  finally{if(button.isConnected&&!managesDisabled)button.disabled=wasDisabled;}
});
document.addEventListener('submit',async event=>{
  const form=event.target.closest('[data-form]');if(!form)return;
  event.preventDefault();if(state.busy)return;state.busy=true;
  const button=document.querySelector(`[type=submit][form="${form.id}"]`),text=button?.textContent;
  if(button){button.disabled=true;button.textContent='正在保存…';}
  const error=$('#form-error',modal);if(error)error.innerHTML='';
  try{await submit(form);}catch(e){formError(e.message);}
  finally{state.busy=false;if(button?.isConnected){button.disabled=false;button.textContent=text;}}
});
document.addEventListener('input', event => {
  const input = event.target, characterForm = input.closest('#character-form');
  if (characterForm && input.name === 'reference_image_url') { scheduleCharacterReferencePreview(characterForm); return; }
  const form = input.closest('#provider-form');
  if (!form) return;
  if (['base_url', 'api_key'].includes(input.name)) invalidateProviderModelsIfChanged(form);
  else if (input.name === 'config') {syncProviderTextSettings(form);syncProviderImageSettings(form);syncProviderVideoSettings(form);}
  else if (['text_stream', 'text_timeout_seconds', 'text_max_retries'].includes(input.name)) updateProviderTextSettings(form);
  else if (['gradio_username','gradio_timeout_seconds'].includes(input.name)) {try{updateProviderVideoSettings(form);}catch(error){formError(error.message);}}
  else if (input.name === 'model') {
    const select = $('#provider-model-select', form);
    if (select) select.value = [...select.options].some(option => option.value === input.value) ? input.value : '';
  }
});
document.addEventListener('change',async event=>{
  const el=event.target;
  try{
    if(el.id==='project-select'){state.loading=true;render();await loadProject(el.value);state.loading=false;state.editingSource=false;render();}
    else if(el.id==='job-filter'){state.jobFilter=el.value;render();}
    else if(el.id==='novel-file')await readNovelFile(el.files[0]);
    else if(el.id==='provider-gradio-file'){try{await importGradioConnection(el.files[0],el.closest('#provider-form'));}finally{el.value='';}}
    else if(el.closest('#character-form')&&el.name==='reference_image_url'){clearTimeout(characterPreviewTimer);updateCharacterReferencePreview(el.closest('#character-form'));}
    else if(el.id==='provider-model-select'){const input=$('[name=model]',$('#provider-form',modal));if(input&&el.value)input.value=el.value;}
    else if(el.closest('#provider-form')&&['base_url','api_key'].includes(el.name)){invalidateProviderModelsIfChanged(el.closest('#provider-form'));}
    else if(el.id==='provider-kind'){const config=$('#provider-config',modal);if(config)config.placeholder=providerPlaceholder(el.value);syncProviderTextSettings(el.closest('#provider-form'));syncProviderImageSettings(el.closest('#provider-form'));syncProviderVideoSettings(el.closest('#provider-form'));}
    else if(el.id==='provider-image-reference-mode')updateProviderImageSettings(el.closest('#provider-form'));
    else if(el.id==='provider-video-reference-mode')updateProviderVideoReferenceSettings(el.closest('#provider-form'));
    else if(el.id==='provider-video-protocol'){const form=el.closest('#provider-form');$('[name=api_key]',form).value='';$('#provider-gradio-import-status',form).hidden=true;updateProviderVideoSettings(form);}
    else if(el.closest('#provider-form')&&['gradio_username','gradio_timeout_seconds'].includes(el.name))updateProviderVideoSettings(el.closest('#provider-form'));
    else if(el.name==='provider_id'&&el.closest('#generate-form'))syncVideoGenerationHint(el.closest('#generate-form'));
    else if(el.closest('#provider-form')&&['text_stream','text_timeout_seconds','text_max_retries'].includes(el.name)){updateProviderTextSettings(el.closest('#provider-form'));}
  }catch(e){state.loading=false;if(modal.open)formError(e.message);else toast(e.message,'error');}
});
document.addEventListener('dragover',event=>{const zone=event.target.closest('#dropzone');if(zone){event.preventDefault();zone.classList.add('drag');}});
document.addEventListener('dragleave',event=>{const zone=event.target.closest('#dropzone');if(zone&&!zone.contains(event.relatedTarget))zone.classList.remove('drag');});
document.addEventListener('drop',async event=>{const zone=event.target.closest('#dropzone');if(!zone)return;event.preventDefault();zone.classList.remove('drag');try{await readNovelFile(event.dataTransfer.files[0]);}catch(e){formError(e.message);}});
modal.addEventListener('click',event=>{if(event.target===modal){const rect=modal.getBoundingClientRect();if(event.clientX<rect.left||event.clientX>rect.right||event.clientY<rect.top||event.clientY>rect.bottom)closeModal();}});
modal.addEventListener('cancel',()=>{confirmCallback=null;clearTimeout(characterPreviewTimer);cancelProviderModelLookup();});
document.addEventListener('load', event => { if (event.target instanceof HTMLImageElement && event.target.matches('[data-reference-image]')) updateReferenceImageState(event.target); }, true);
document.addEventListener('error', event => {
  const image=event.target;
  if (!(image instanceof HTMLImageElement)) return;
  if (image.matches('[data-reference-image]')) updateReferenceImageState(image, true);
  else if (image.matches('[data-character-avatar]')) image.replaceWith(document.createTextNode(image.dataset.avatarInitial||'人'));
}, true);
bootstrap();
