"""Verify an unmodified TAS in a private copy of the patched Windows game."""
from pathlib import Path
import argparse, csv, hashlib, json, os, re, shutil, subprocess, sys, tempfile
import zlib, struct
from repro_host import pin_cpu

here = Path(__file__).resolve().parent
repo = here.parents[1]

def digest(file):
    return hashlib.sha256(file.read_bytes()).hexdigest()

def replay(a):
    out = a.out.resolve()
    movie = a.movie.resolve(strict=True)
    trace = a.trace.resolve(strict=True)
    game = a.assets.resolve(strict=True)
    raw = movie.read_bytes()
    size, = struct.unpack_from('<I',raw)
    if not size or size % 8 or len(zlib.decompress(raw[4:])) != size:
        raise ValueError('Expected 8 bytes per TAS frame')
    if a.render_from < 0:
        raise ValueError('--render-from requires a non-negative frame number')
    if not 1 <= a.level <= 13:
        raise ValueError('Invalid level')
    pin_cpu(a.cpu)
    source = a.source.resolve(strict=True)
    if out.is_relative_to(source):
        raise ValueError('Choose an output path outside the game directory')
    out.mkdir(parents=True, exist_ok=False)
    shutil.copyfile(movie, out/'input.tas')
    with tempfile.TemporaryDirectory(dir=out, prefix='game_') as temp:
        lab = Path(temp)
        shutil.copytree(source,lab,dirs_exist_ok=True,ignore=shutil.ignore_patterns(
            'TrajectoryLogs','TASRecords','*.log','*.csv','*.tas'))
        mods = lab/'ModLoader'
        (mods/'TASRecords').mkdir(exist_ok=True)
        shutil.copyfile(out/'input.tas',mods/'TASRecords/Trial.tas')
        shutil.copyfile(a.logger,mods/'Mods/TrajectoryLogger.bmodp')
        cfg = mods/'Configs/TASSupport.cfg'
        s = re.sub(r'AutoLoadLevel \d+', 'AutoLoadLevel '+str(a.level),cfg.read_text())
        s = re.sub(r'ExitOnDead \d+', 'ExitOnDead 0',s)
        s, changed = re.subn(r'\bSkipRenderUntil \d+', f'SkipRenderUntil {a.render_from}', s)
        if changed != 1 or not all(x in s for x in ('AutoLoadTAS Trial','ExitOnFinish 1')):
            raise ValueError('This source directory is missing the expected TASSupport playback settings')
        cfg.write_text(s)
        replay_config = digest(cfg)
        cfg = mods/'Configs/BallanceContactStabilizer.cfg'
        s = re.sub(r'B Enabled \d+', 'B Enabled 1', cfg.read_text())
        if 'B Enabled 1' not in s or not (mods/'Mods/BallanceContactStabilizer.bmodp').is_file():
            raise ValueError('BallanceContactStabilizer is required in the source game directory')
        cfg.write_text(s)
        cfg = 'Demo {\n\tI LogFrom 0\n\tI RealtimeFrom -1\n\tI RealtimeFPS 240\n\tI PauseAt -1\n}\nBatch {\n\tB CompactOutput 1\n}\nCapture {\n\tS Frames \n}\n'
        if a.matrices:
            cfg = cfg.replace('CompactOutput 1', 'CompactOutput 0')
        (mods/'Configs/TrajectoryLogger.cfg').write_text(cfg)
        files = [movie,trace]+list((mods/'Mods').glob('*.bmodp'))+list(lab.rglob('Physics_RT.dll'))
        meta = dict(level=a.level, render_from=a.render_from, replay_config=replay_config,
                    files={p.name:digest(p) for p in files})
        si = subprocess.STARTUPINFO()
        si.dwFlags |= subprocess.STARTF_USESHOWWINDOW
        si.wShowWindow = 0
        with subprocess.Popen([str(lab/'Bin/Player.exe')],cwd=lab/'Bin',startupinfo=si,
                              creationflags=subprocess.BELOW_NORMAL_PRIORITY_CLASS) as p:
            try:
                meta['exit_code'] = p.wait(timeout=240 if a.render_from>=size//8 else 1800)
            except BaseException:
                p.terminate()
                raise
        shutil.copyfile(mods/'ModLoader.log',out/'ModLoader.log')
        log_text = (out/'ModLoader.log').read_text(encoding='utf-8', errors='replace')
        meta['stable_order_confirmed'] = any('BallanceContactStabilizer/INFO' in line and
                                             'stable CK object IDs' in line for line in log_text.splitlines())
        if not meta['stable_order_confirmed']:
            raise RuntimeError('The playback log did not confirm CK ID contact order')
        log = next((mods/'TrajectoryLogs').glob('trajectory_*pid%d.csv'%p.pid))
        shutil.copyfile(log,out/'native.csv')
    with (out/'native.csv').open() as f:
        next(f)
        start = None
        events = []
        for i,line in enumerate(f):
            row = line.split(',')
            if int(row[0])!=i: raise ValueError('non-contiguous original replay')
            if start is None and row[5]=='1' and row[14]!='-1':start=i
            if row[19].strip('"'):events.append([i,row[19].strip('"')])
    if start is None: raise ValueError('no active ball')
    frames = size//8
    subprocess.run([str(trace),str(out/'input.tas'),str(out/'rust.csv'),str(min(i+1,frames)),str(a.level)],
                   cwd=game, check=True, timeout=240)
    with (out/'rust.csv').open() as f:
        next(f)
        for line in f: last=line.strip().split(',')
    report=json.loads(subprocess.check_output([sys.executable,str(here/'compare_trace.py'),
            str(out/'native.csv'),str(out/'rust.csv'),'--start',str(start),'--report-only'], text=True))
    meta.update(input_frames=frames,native_end=i,rust_end=int(last[0]),native_events=events,
                native_energy=int(row[-2]),native_lives=int(row[-1]),
                native_sha256=digest(out/'native.csv'),rust_sha256=digest(out/'rust.csv'),
                rust_last_event=last[14],compare=report)
    if a.matrices:
        import matrix_check
        end = report['last_common_frame']
        args = [str(end+1), str(a.level)]
        pose, cams = out/'pose.bin', out/'cameras.bin'
        for binary, outputs in [('audit_trace.exe', [os.devnull, os.devnull, str(pose)]),
                                ('camera_trace.exe', [str(cams)])]:
            exe = trace.parent/binary
            meta['files'][binary] = digest(exe)
            subprocess.run([str(exe), str(out/'input.tas'), *outputs, *args],
                           cwd=game, check=True, timeout=240)
        # SkipRenderUntil uses the incremented input counter.
        first_draw = max(0, a.render_from - 1)
        if first_draw <= end:
            exe = trace.parent/'render_camera.exe'
            meta['files'][exe.name] = digest(exe)
            sampled, drawn = out/'sampled.bin', out/'drawn.bin'
            meta['first_rendered_index'] = first_draw
            subprocess.run([str(exe), str(cams), str(sampled), str(first_draw), str(drawn)],
                           cwd=game, check=True, timeout=240)
            meta['camera_buffers'] = {b.name:digest(b) for b in (cams, sampled, drawn)}
            cams = sampled
        meta['matrices'] = matrix_check.compare(out/'native.csv', pose, cams, start, end)
        meta['matrix_match'] = matrix_check.matches(meta['matrices'])
    if a.clocks:
        import clock_check
        end = report['last_common_frame']
        exe = trace.parent/'score_trace.exe'
        meta['files'][exe.name] = digest(exe)
        ticks = out/'clocks.csv'
        subprocess.run([str(exe), str(out/'input.tas'), str(ticks), str(end+1), str(a.level)],
                       cwd=game, check=True, timeout=240)
        meta['clocks'] = clock_check.compare(out/'native.csv', ticks, start, end)
        meta['clock_match'] = clock_check.matches(meta['clocks'])
        meta['clock_sha256'] = digest(ticks)
    (out/'result.json').write_text(json.dumps(meta,indent=2))
    print(json.dumps(meta,indent=2))
    if not meta.get('matrix_match', True) or not meta.get('clock_match', True):return 1
    if report['event_differences'] or any(report[k]['different'] or report[k]['missing']
            for k in ('scene','velocity','angular','energy','lives')):return 1
    # The retail logger may continue to write menu rows after the last life.
    # Allow the common trace to end there only if the death event also agrees.
    done = report['rust_game_over']
    if done is not None and done == int(last[0]) and report['events'][-1:] == [[done-2, 'ball_off']]:
        return 0
    if (i<frames-1 and not any('level_finish' in e for _,e in events)) or int(last[0])<min(i,frames-1):return 2
    return 0

if __name__=='__main__':
    ap=argparse.ArgumentParser(description=__doc__)
    ap.add_argument('movie',type=Path)
    ap.add_argument('out',type=Path,help='new output directory')
    ap.add_argument('--level',type=int,default=13)
    ap.add_argument('--cpu',type=int)
    ap.add_argument('--render-from',type=int,default=999999,
                    help='Resume retail rendering at this input frame (0 for the whole run)')
    ap.add_argument('--matrices',action='store_true',help='Also check the player and six camera transforms (full native CSV)')
    ap.add_argument('--clocks',action='store_true',help='Also check SR milliseconds, in-level HS, energy and lives')
    ap.add_argument('--trace',type=Path,default=repo/'target/fast/hs13_trace.exe')
    ap.add_argument('--source',type=Path,required=True)
    ap.add_argument('--logger',type=Path,required=True)
    ap.add_argument('--assets',type=Path,default=repo)
    args = ap.parse_args()
    if os.name != 'nt':
        ap.error('The original Player requires Windows')
    sys.exit(replay(args))
