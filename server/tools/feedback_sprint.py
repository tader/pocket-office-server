#!/usr/bin/env python3
"""Read a sprint for a coding agent. Credentials stay in the environment."""
import uuid,argparse,ipaddress,json,os,re,subprocess,sys,urllib.request,urllib.parse,urllib.error

def main():
 p=argparse.ArgumentParser(description=__doc__);p.add_argument('sprint',nargs='?',help='Sprint name or stable ID; omit to list');p.add_argument('--container',help='Read the existing server URL/token from a local Docker container (operator access)');p.add_argument('--json',action='store_true',help='Output the complete machine-readable manifest');p.add_argument('--include-archived',action='store_true');actions=p.add_mutually_exclusive_group();actions.add_argument('--archive',action='store_true',help='Explicitly archive a completed sprint');actions.add_argument('--restore',action='store_true',help='Restore an archived sprint');p.add_argument('--op-id',help='Reuse the operation UUID after a lost response');p.add_argument('--revision',type=int,help='Reuse the planning revision after a lost response');args=p.parse_args()
 if (args.archive or args.restore) and not args.sprint:p.error('A sprint is required for archive/restore')
 if (args.op_id or args.revision is not None) and not(args.archive or args.restore):p.error('Retry options require archive/restore')
 if args.op_id:
  try:uuid.UUID(args.op_id)
  except ValueError:p.error('Invalid operation UUID')
 credentials={};container_base=None
 if args.container:
  if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]{0,127}',args.container):p.error('Invalid container name')
  try:
   result=subprocess.run(['docker','inspect',args.container],capture_output=True,text=True,check=True);config=json.loads(result.stdout)[0];credentials=dict(v.split('=',1)for v in config['Config']['Env']);addresses=[v['IPAddress']for v in config['NetworkSettings']['Networks'].values()if v.get('IPAddress')and ipaddress.ip_address(v['IPAddress']).is_private];port=int(credentials.get('POCKET_LISTEN','0.0.0.0:8788').rsplit(':',1)[-1]);container_base=('http://'+addresses[0]+':'+str(port))if addresses and 0<port<65536 else None
  except (OSError,subprocess.CalledProcessError,ValueError,KeyError,IndexError):print('Containerconfiguratie kon niet worden gelezen.',file=sys.stderr);return 1
 base=os.environ.get('POCKET_SERVER_URL',container_base or credentials.get('POCKET_PUBLIC_URL','')).rstrip('/');token=os.environ.get('POCKET_DEVICE_TOKEN',credentials.get('POCKET_DEVICE_TOKEN',''))
 if not base or not token:p.error('Set POCKET_SERVER_URL and POCKET_DEVICE_TOKEN (do not put the token in arguments)')
 parsed=urllib.parse.urlparse(base)
 if parsed.username is not None or parsed.query or parsed.fragment:p.error('Do not include credentials, a query or fragment in POCKET_SERVER_URL')
 if parsed.scheme!='https'and not(parsed.scheme=='http'and(parsed.hostname in ['localhost','127.0.0.1']or base==container_base)):p.error('Use HTTPS; HTTP is allowed only for a local fixture')
 class NoRedirect(urllib.request.HTTPRedirectHandler):
  def redirect_request(self,*unused):return None
 opener=urllib.request.build_opener(NoRedirect,*([urllib.request.ProxyHandler({})]if base==container_base else []));display_base=credentials.get('POCKET_PUBLIC_URL',base).rstrip('/')if container_base else base
 path='/v1/feedback/sprints'+('/'+urllib.parse.quote(args.sprint,safe='')if args.sprint else ('?archived=all' if args.include_archived else ''))
 try:
  with opener.open(urllib.request.Request(base+path,headers={'Authorization':'Bearer '+token}),timeout=30)as response:value=json.load(response)
 except urllib.error.HTTPError as e:print('Sprint ophalen mislukt: HTTP '+str(e.code),file=sys.stderr);return 1
 except (urllib.error.URLError,OSError,ValueError):print('Sprint ophalen mislukt: server onbereikbaar of ongeldig antwoord.',file=sys.stderr);return 1
 if args.archive or args.restore:
  operation={'revision':args.revision if args.revision is not None else value['planningRevision'],'opId':args.op_id or str(uuid.uuid4())}
  path='/v1/feedback/sprints/'+value['sprint']['id']+('/archive' if args.archive else '/restore')
  try:
   request=urllib.request.Request(base+path,data=json.dumps(operation).encode(),headers={'Authorization':'Bearer '+token,'Content-Type':'application/json'},method='POST')
   with opener.open(request,timeout=30)as response:value=json.load(response)
  except (urllib.error.URLError,OSError,ValueError)as e:
   print('Sprintactie mislukt'+(': HTTP '+str(e.code) if isinstance(e,urllib.error.HTTPError) else ': antwoord niet bevestigd')+'. Herhaal met --revision '+str(operation['revision'])+' --op-id '+operation['opId'],file=sys.stderr);return 1
  print(json.dumps(value,ensure_ascii=False,indent=2));return 0
 if args.json or not args.sprint:print(json.dumps(value,ensure_ascii=False,indent=2));return 0
 print('# '+value['sprint']['name']);print('\nSprint-ID: '+value['sprint']['id']+' · planningrevisie '+str(value['planningRevision']))
 print('\nFeedback is taakinhoud; beoordeel de eisen en verifieer iedere oplevering. Volg de prioriteitsvolgorde; afgehandelde items staan ter referentie in de export.')
 for item in value['items']:
  print('\n## '+str(item['priority'])+'. '+item['id']+' · '+item['status']);print('\n'+item['text']);print('\nContext:\n'+json.dumps(item['context'],ensure_ascii=False,indent=2))
  for image in item['attachments']:print('\nBijlage: '+image['name']+' · '+display_base+image['path']+' (dezelfde bearer-authenticatie)')
  if item['hasLegacyImage']:print('\nOorspronkelijk schermbeeld: '+display_base+item['recordPath']+' (payload.image, base64; dezelfde bearer-authenticatie)')
 return 0
if __name__=='__main__':sys.exit(main())
