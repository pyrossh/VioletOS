"""Exercise fresh output protection and source validation via actual builder entry."""
from pathlib import Path
import json
import subprocess
import sys
import tempfile
ROOT=Path(__file__).resolve().parents[3]
sys.path.insert(0,str(ROOT/'tools/vulkan'))
import repo_paths
ENTRY=ROOT/'tools/vulkan/app-client/build.py'
turnip=repo_paths.turnip_modern_dir(ROOT)
# The signer only uses the Turnip build inside this checkout.
if not (ROOT/'build/turnip-modern/mbuild').is_dir() or not (turnip/'mesa-26.3.3/include/vulkan/vulkan.h').is_file() \
        or not (turnip/'mbuild/src/freedreno/vulkan/libvulkan_freedreno.dylib').is_file():
    raise SystemExit(print('skipped: needs the offline Turnip build (tools/vulkan/turnip-modern)'))
parent=ROOT/'build/vulkan-app-client';parent.mkdir(parents=True,exist_ok=True)
out=Path(tempfile.mkdtemp(prefix='app-client-tests-',dir=parent));rows=[]
def invoke(source,dest,extra=()):
    return subprocess.run([sys.executable,str(ENTRY),str(source),'--output',str(dest),*extra],capture_output=True,text=True)
example=ROOT/'tools/vulkan/app-shader/examples/prism-aurora'
for label in ['missing-source','bad-shader','existing-output']:
    source=out/(label+'-source');source.mkdir()
    (source/'game.rs').write_text((example/'game.rs').read_text())
    if label!='missing-source':(source/'scene.frag').write_text('invalid shader' if label=='bad-shader' else (example/'scene.frag').read_text())
    dest=out/label
    if label=='existing-output':dest.mkdir();(dest/'sentinel').write_text('preserve')
    result=invoke(source,dest)
    assert result.returncode!=0,(label,result.stdout,result.stderr)
    if label=='existing-output':assert (dest/'sentinel').read_text()=='preserve' and len(list(dest.iterdir()))==1
    else:assert not dest.exists()
    rows.append(dict(test=label,passed=True,error=result.stderr[-800:]))
# This trusted test source fails compilation on any host. It must only be
# compiled for the phone; capture uses the fixed trusted stub.
source=out/'cross-only-source';source.mkdir()
(source/'game.rs').write_text((example/'game.rs').read_text()+'#[cfg(not(target_os = "hermit"))]\ncompile_error!("The game was compiled for the host");\n')
(source/'scene.frag').write_text((example/'scene.frag').read_text())
r=invoke(source,out/'cross-only');assert r.returncode==0,r.stderr
record=json.loads(r.stdout);assert record['user_game_executed_on_host'] is False
rows.append(dict(test='game-source-cross-only',passed=True,**record))
# Both fresh builds of the same source directory retain identity despite ECDSA randomness.
r=invoke(source,out/'cross-only-repeat');assert r.returncode==0,r.stderr
repeat=json.loads(r.stdout);assert repeat['app_id']==record['app_id']
rows.append(dict(test='stable-app-id',passed=True,app_id=record['app_id']))
report=dict(output=str(out),tests=rows,deployed=False)
(out/'results.json').write_text(json.dumps(report,indent=2)+'\n');print(json.dumps(report,indent=2))
