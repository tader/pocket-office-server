"""Actual Rust-client calendar queue/overlay roundtrip; called only by local fixtures."""
import copy,json,pathlib,sqlite3,time,uuid
from office_sync import Client

def run(tmp,url,server_db,source,call,writes):
 path=pathlib.Path(tmp)/'native-calendar.sqlite';client=Client(path)
 def sync():
  for _ in range(100):
   prepared=client.call('office_prepare',peer=url)
   status,response=call('/v1/sync',dict(prepared,kinds=['word','sheet','agenda-item','agenda-mark','calendar-source','calendar-command','folder','shortcut']))
   assert status==200,response
   result=client.call('office_apply',response=response)
   if not result['again']:return
  raise AssertionError('Native sync did not settle')
 def view():return client.call('office_calendar_view')
 def command(id):return next(c['payload']for c in view()['commands']if c['id']==id)
 def wait(id,state):
  end=time.monotonic()+20
  while time.monotonic()<end:
   sync()
   if command(id)['status']==state:return command(id)
   time.sleep(.1)
  raise AssertionError(f'Native command did not reach {state}: '+json.dumps(command(id)))
 try:
  client.call('office_calendar_capabilities',enabled=True);sync();sync();assert any(s['sourceId']==source and s['canWrite']for s in view()['sources'])
  event={'title':'Native roundtrip fixture','start':{'dateTime':'2026-11-04T11:00:00Z','timeZone':'UTC'},'end':{'dateTime':'2026-11-04T12:00:00Z','timeZone':'UTC'}}
  id=str(uuid.uuid4());payload={'sourceId':source,'action':'create','event':event}
  client.call('office_calendar_submit',id=id,payload=payload);assert any(e.get('calendarCommand')==id for e in view()['entries'])
  prepared=client.call('office_prepare',peer=url);assert len(prepared['operations'])==1;assert prepared['operations'][0]['kind']=='calendar-command'
  before=len(writes);assert call('/v1/sync',prepared)[0]==200 # Deliberately lose the response.
  assert client.call('office_prepare',peer=url)['operations']==prepared['operations']
  accepted=wait(id,'confirmed');assert len(writes)==before+1
  entry=next(e for e in view()['entries']if e.get('external',{}).get('eventId')==accepted['outcome']['resourceId']);assert 'calendarCommand'not in entry
  assert client.call('office_prepare',peer=url)['operations']==[]
  doc=next(d for d in client.call('list')if d['kind']=='agenda')
  client.call('agenda_put',documentId=doc['id'],entry=dict(entry,done=True),baseline=entry);sync()
  update=str(uuid.uuid4());client.call('office_calendar_submit',id=update,payload={'sourceId':source,'action':'update','target':entry['id'],'version':entry['external']['version'],'changes':{'title':'Native updated'}})
  assert next(e for e in view()['entries']if e['id']==entry['id'])['title']=='Native updated'
  raw=next(d for d in client.call('list')if d['kind']=='agenda')['body'];assert next(e for e in raw if e['id']==entry['id'])['title']=='Native roundtrip fixture'
  wait(update,'confirmed');entry=next(e for e in view()['entries']if e['id']==entry['id']);assert entry['done'] is True;assert entry['external']['version']=='v2';assert len(writes)==before+2
  stale=str(uuid.uuid4());client.call('office_calendar_submit',id=stale,payload={'sourceId':source,'action':'update','target':entry['id'],'version':'stale','changes':{'title':'Native conflict'}});wait(stale,'conflict')
  review=str(uuid.uuid4());client.call('office_calendar_submit',id=review,payload={'sourceId':source,'action':'update','target':entry['id'],'version':'v2','changes':{'title':'Native reviewed'},'resolves':stale});wait(review,'confirmed')
  reviewed=next(e for e in view()['entries']if e['id']==entry['id']);assert reviewed['title']=='Native reviewed';assert 'calendarCommand'not in reviewed;assert next(c for c in view()['commands']if c['id']==stale)['resolved']is True;assert reviewed['done']is True
  delete=str(uuid.uuid4());client.call('office_calendar_submit',id=delete,payload={'sourceId':source,'action':'delete','target':entry['id'],'version':'v3'});wait(delete,'confirmed');assert all(e['id']!=entry['id']for e in view()['entries']);assert len(writes)==before+4
  # Permission revoked during offline use: canonical receipt alone resolves the intent.
  rejected=str(uuid.uuid4());client.call('office_calendar_submit',id=rejected,payload=payload)
  cfg=next(c['config']for c in call('/admin/calendars')[1]['calendars']if c['id']==source);cfg['allowWrite']=False;assert call('/admin/calendars',{'id':source,'config':cfg})[0]==200
  prepared=client.call('office_prepare',peer=url);status,response=call('/v1/sync',prepared);assert status==200
  response['changes']=[];response['cursor']=prepared['cursor'];response['hasMore']=False
  client.call('office_apply',response=response);assert command(rejected)['status']=='rejected';assert client.call('office_prepare',peer=url)['operations']==[];assert len(writes)==before+4
  cfg['allowWrite']=True;assert call('/admin/calendars',{'id':source,'config':cfg})[0]==200;sync()
  uncertain=str(uuid.uuid4());client.call('office_calendar_submit',id=uncertain,payload=dict(payload,event=dict(event,title='uncertain')));wait(uncertain,'uncertain');assert len(writes)==before+5
  client.close();client=Client(path);sync();assert command(uncertain)['status']=='uncertain';assert client.call('office_prepare',peer=url)['operations']==[];time.sleep(.2);assert len(writes)==before+5
  print('PASS: native Rust queue/overlays → real server → fixture Calendar, lost-response replay, create/update/delete confirmation, stable IDs/marks, canonical offline rejection, restart/uncertain no resend')
 finally:client.close()
