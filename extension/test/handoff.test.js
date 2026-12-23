import test from 'node:test';
import assert from 'node:assert/strict';
import { directFile, attachment, quietWindow, cancelAccepted } from '../lib/capture.js';

const url = 'https://cdimage.ubuntu.test/releases/ubuntu-26.04.1-desktop-arm64.iso';
const headers = { url, method: 'GET', type: 'main_frame', statusCode: 200, tabId: 4,
  responseHeaders: [{ name: 'Content-Type', value: 'application/octet-stream' }] };

test('only unambiguous file links and attachment responses qualify', () => {
  assert.equal(directFile(url), true);
  for (const suffix of ['.html', '.pdf', '/index', '#section', '.js', '.jpg']) {
    assert.equal(directFile(url + suffix), false);
  }
  assert.equal(directFile('blob:' + url), false);
  assert.equal(directFile('https://user@site.test/file.iso'), false);
  assert.equal(attachment(headers), true);
  assert.equal(attachment({...headers,url:'https://site.test/download',
    responseHeaders:[{name:'Content-Disposition',value:'attachment; filename=test.zip'}]}),true);
  for(const patch of [{method:'POST'},{statusCode:302},{type:'xmlhttprequest'},{tabId:-1},
    {responseHeaders:[{name:'content-type',value:'text/html'}]}]){
    assert.equal(attachment({...headers,...patch}),false);
  }
});

test('only a confirmed cancellation removes its specific interrupted entry', async () => {
  const calls=[];
  const api={cancel:async id=>calls.push(id),erase:async query=>calls.push(query)};
  await cancelAccepted(api,5);
  assert.deepEqual(calls,[5,{id:5,state:'interrupted',error:'USER_CANCELED'}]);
  api.cancel=async()=>{throw Error('finished')};
  await assert.rejects(cancelAccepted(api,6));
  assert.equal(calls.length,2);
  await assert.rejects(cancelAccepted(api,undefined));
  assert.equal(calls.length,2);
});

test('temporary UI suppression is bounded and concurrent transfers release independently',async()=>{
  const calls=[];
  const guard=quietWindow(async x=>calls.push(x),20);
  guard.prepare(url);
  const end=guard.claim(url);
  guard.prepare(url+'2');
  const end2=guard.claim(url+'2');
  await end();
  assert.deepEqual(calls,[false]);
  await end2();
  assert.deepEqual(calls,[false,true]);
  guard.prepare(url);
  await guard.restore();
  assert.deepEqual(calls,[false,true,false,true]);
  guard.prepare(url);
  await new Promise(done=>setTimeout(done,60));
  assert.deepEqual(calls,[false,true,false,true,false,true]);
  assert.equal(guard.claim(url),null);
});
