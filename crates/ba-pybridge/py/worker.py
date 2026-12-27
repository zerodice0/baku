import builtins
import code
import contextlib
import io
import os
import pathlib
import re
import rlcompleter
import stat
import sys
import traceback
import unicodedata
import bpy
import _ba_compat as compat

_native_open=io.open
_native_exists=os.path.exists
_native_isfile=os.path.isfile
_native_path_exists=pathlib.Path.exists
_native_path_isfile=pathlib.Path.is_file
_native_scandir=os.scandir
_active=False


class _JournaledFile(io.BytesIO):
    def __init__(self,path,mode,initial):
        super().__init__(initial); self.name=path; self.mode=mode
        if 'a' in mode: self.seek(0,io.SEEK_END)
    def close(self):
        if not self.closed and _active: _rpc('file_write',self.name,self.getvalue())
        super().close()


def _open(file,mode='r',buffering=-1,encoding=None,errors=None,newline=None,closefd=True,opener=None):
    if not _active or isinstance(file,int) or opener is not None:
        return _native_open(file,mode,buffering,encoding,errors,newline,closefd,opener)
    path=os.fsdecode(file)
    writing=any(flag in mode for flag in 'wax+')
    # Explicit internal temporary files may use ordinary POSIX semantics inside the sandbox.
    scratch=bpy.app.tempdir
    if scratch and os.path.commonpath((scratch,os.path.abspath(path)))==os.path.normpath(scratch):
        return _native_open(file,mode,buffering,encoding,errors,newline,closefd,opener)
    if not writing:
        try: return _native_open(file,mode,buffering,encoding,errors,newline,closefd,opener)
        except (PermissionError,FileNotFoundError) as err:
            try: result=io.BytesIO(_rpc('file_read',path))
            except RuntimeError: raise err from None
    else:
        if opener is not None or not closefd: raise ValueError('a custom opener cannot write through the session jail')
        exists=_exists(path,_native_isfile)
        if 'x' in mode and exists: raise FileExistsError(path)
        if mode.startswith('r') and not exists: raise FileNotFoundError(path)
        initial=_rpc('file_read',path) if exists and ('a' in mode or mode.startswith('r')) else b''
        result=_JournaledFile(path,mode,initial)
    if 'b' in mode: return result
    return io.TextIOWrapper(result,encoding=encoding or 'utf-8',errors=errors,newline=newline,line_buffering=buffering==1)


def _exists(path,original):
    if original(path): return True
    if not _active or isinstance(path,int): return False
    try: return bool(_rpc('file_exists',os.fsdecode(path)))
    except RuntimeError: return False


class _DirEntry:
    def __init__(self,path,name):
        self.name=name
        self.path=os.path.join(path,name)
    def __fspath__(self): return self.path
    def inode(self): return self.stat(follow_symlinks=False).st_ino
    def stat(self,*,follow_symlinks=True): return os.stat(self.path,follow_symlinks=follow_symlinks)
    def is_dir(self,*,follow_symlinks=True):
        try: return stat.S_ISDIR(self.stat(follow_symlinks=follow_symlinks).st_mode)
        except FileNotFoundError: return False
    def is_file(self,*,follow_symlinks=True):
        try: return stat.S_ISREG(self.stat(follow_symlinks=follow_symlinks).st_mode)
        except FileNotFoundError: return False
    def is_symlink(self): return os.path.islink(self.path)


class _Scandir:
    def __init__(self,entries): self._entries=iter(entries)
    def __iter__(self): return self
    def __next__(self): return next(self._entries)
    def __enter__(self): return self
    def __exit__(self,*_exc): self.close()
    def close(self): self._entries=iter(())


def _scandir(path=None):
    try: return _native_scandir(path)
    except PermissionError as error:
        if not _active or path is None or isinstance(path,int): raise
        path=os.fspath(path)
        try: names=_rpc('file_scandir',os.fsdecode(path))
        except RuntimeError: raise error from None
        return _Scandir(_DirEntry(path,os.fsencode(name) if isinstance(path,bytes) else name) for name in names)


os.scandir=_scandir
builtins.open=io.open=_open
os.path.exists=lambda path:_exists(path,_native_exists)
os.path.isfile=lambda path:_exists(path,_native_isfile)
pathlib.Path.exists=lambda self,*args,**kwargs:_exists(self,lambda path:_native_path_exists(path,*args,**kwargs))
pathlib.Path.is_file=lambda self,*args,**kwargs:_exists(self,lambda path:_native_path_isfile(path,*args,**kwargs))


class _Console(code.InteractiveConsole):
    def __init__(self):
        super().__init__({'__name__':'__console__','bpy':bpy,'C':bpy.context,'D':bpy.data})
        self.current=''; self.cursor=0; self.anchor=0; self.lang='python'
        self.rows=[]; self.history=[]; self.history_index=0; self.draft=''
        self.replace_scrollback=False
        self.scroll_selection=None
        self.prompt='>>> '
    def persisted_history(self):
        return [[line,len(line.encode()),1] for line in self.history]+[[self.current,len(self.current[:self.cursor].encode()),1]]
    def restore_history(self,rows):
        if not rows: return
        self.history=[row[0] for row in rows[:-1]]
        self.history_index=len(self.history)
        text,index,_=rows[-1]
        self.set_line(text,len(text.encode()[:index].decode(errors='ignore')))
    def output(self,typ,text):
        self.rows.extend({'type':typ,'text':seg} for seg in text.splitlines() or [''])
    def write(self,data): self.output('ERROR',data)
    def change(self,text,first=None,last=None):
        self.scroll_selection=None
        if first is None: first,last=sorted((self.cursor,self.anchor))
        self.current=self.current[:first]+text+self.current[last:]
        self.cursor=self.anchor=first+len(text)
    def set_line(self,line,cursor=None):
        self.scroll_selection=None
        self.current=line
        self.cursor=self.anchor=len(line) if cursor is None else max(0,min(len(line),cursor))
    def store(self):
        if self.current and (not self.history or self.history[-1]!=self.current): self.history.append(self.current)
        self.history_index=len(self.history)
    def _step(self,kind):
        text,i=self.current,self.cursor
        if kind=='LINE_BEGIN': return 0
        if kind=='LINE_END': return len(text)
        if kind=='PREVIOUS_CHARACTER': return max(0,i-1)
        if kind=='NEXT_CHARACTER': return min(len(text),i+1)
        word=lambda c:c.isalnum() or c=='_'
        if kind=='PREVIOUS_WORD':
            while i and not word(text[i-1]): i-=1
            while i and word(text[i-1]): i-=1
            return i
        if kind=='NEXT_WORD':
            while i<len(text) and not word(text[i]): i+=1
            while i<len(text) and word(text[i]): i+=1
            return i
        raise ValueError(f'unknown console movement {kind!r}')
    def autocomplete(self):
        m=re.search(r'[\w.]*$',self.current[:self.cursor])
        prefix=m.group(0)
        if not prefix: return False
        complete=rlcompleter.Completer(self.locals)
        matches=complete.attr_matches(prefix) if '.' in prefix else complete.global_matches(prefix)
        common=os.path.commonprefix(matches)
        if common and common!=prefix: self.change(common,m.start(),self.cursor)
        if len(matches)>1: self.output('INFO','  '.join(matches))
        return bool(matches)
    def selection(self):
        if self.scroll_selection is not None: return self.scroll_selection
        return sorted(len(self.current[i:].encode()) for i in (self.cursor,self.anchor))
    def select(self,first,last):
        self.scroll_selection=sorted((first,last))
        length=len(self.current.encode())
        def index(offset): return len(self.current.encode()[:max(0,length-offset)].decode(errors='ignore'))
        if min(first,last)<=length:
            self.anchor=index(first)
            self.cursor=index(last)
        else:
            self.anchor=self.cursor
    def visible_lines(self):
        yield self.prompt+self.current
        for row in reversed(self.rows): yield row['text']
    def pick(self,x,y,k):
        width=k.get('char_width',8)
        lines=max(1,(k.get('region_width',800)-20)//width)
        target_col=max(0,(x-4+k.get('line_height',12)//4)//width)
        target_row=max(0,(y+k.get('scroll_y',0)-4)//k.get('line_height',12))
        offset=0
        for text in self.visible_lines():
            display=[[]]
            column=byte=0
            for char in text:
                cells=4-column%4 if char=='\t' else 0 if unicodedata.combining(char) else 2 if unicodedata.east_asian_width(char) in ('W','F') else 1
                if column+cells>lines and display[-1]:
                    column=0
                    display.append([])
                display[-1].append((byte,column))
                column+=cells
                byte+=len(char.encode())
            if target_row<len(display):
                row=len(display)-1-target_row
                columns=display[row]
                end=display[row+1][0][0] if row+1<len(display) and display[row+1] else byte
                hit=next((start for start,col in columns if col>=target_col),end)
                return offset+byte-hit
            target_row-=len(display)
            offset+=byte+1
        return max(0,offset-1)
    def selected_text(self):
        first,last=self.selection()
        lines=list(self.visible_lines())
        lines.reverse()
        tape='\n'.join(lines).encode()
        return tape[max(0,len(tape)-last):max(0,len(tape)-first)].decode(errors='ignore')

    def run(self,op,k):
        if op=='history_append':
            text=k.get('text','')
            if k.get('remove_duplicates',False) and text==self.current: return 'FINISHED'
            self.store(); self.set_line(text,k.get('current_character',0))
        elif op=='scrollback_append':
            if self.scroll_selection is not None:
                self.scroll_selection=None
                self.anchor=self.cursor
            typ=k.get('type','OUTPUT')
            if typ not in {'OUTPUT','INPUT','INFO','ERROR'}: raise ValueError(f'unknown console line type {typ!r}')
            self.output(typ,k.get('text',''))
        elif op=='clear':
            if k.get('scrollback',True):
                self.rows.clear(); self.replace_scrollback=True
                if self.scroll_selection is not None: self.scroll_selection=None; self.anchor=self.cursor
            if k.get('history',False): self.history.clear(); self.history_index=0; self.set_line('')
        elif op=='clear_line':
            if not self.current: return 'CANCELLED'
            self.store(); self.set_line('')
        elif op=='insert': self.change(k.get('text',''))
        elif op=='history_cycle':
            if self.history_index==len(self.history): self.draft=self.current
            next_index=self.history_index+(-1 if k.get('reverse',False) else 1)
            if not 0<=next_index<=len(self.history): return 'CANCELLED'
            self.history_index=next_index
            self.set_line(self.draft if next_index==len(self.history) else self.history[next_index])
        elif op=='move':
            self.scroll_selection=None
            self.cursor=self._step(k.get('type','LINE_BEGIN'))
            if not k.get('select',False): self.anchor=self.cursor
        elif op=='delete':
            if self.cursor==self.anchor:
                p=self._step(k.get('type','NEXT_CHARACTER'))
                if p==self.cursor: return 'CANCELLED'
                self.anchor=p
            self.change('')
        elif op in ('indent','unindent','indent_or_autocomplete'):
            if op=='indent_or_autocomplete' and self.current[:self.cursor].strip():
                self.autocomplete(); return 'FINISHED'
            spaces=len(self.current)-len(self.current.lstrip(' '))
            if op=='unindent':
                if not spaces: return 'CANCELLED'
                n=spaces%4 or 4; self.current=self.current[n:]; self.cursor=max(0,self.cursor-n); self.anchor=max(0,self.anchor-n)
            else:
                n=4-spaces%4; self.current=' '*n+self.current; self.cursor+=n; self.anchor+=n
        elif op=='copy':
            first,last=self.selection()
            if first==last: return 'CANCELLED'
            _rpc('clipboard',self.selected_text())
            if k.get('delete',False):
                if first<len(self.current.encode()): self.change('')
                else: self.scroll_selection=None; self.anchor=self.cursor
        elif op=='paste':
            text=_rpc('clipboard')
            if not text: return 'CANCELLED'
            lines=text.replace('\r\n','\n').replace('\r','\n').split('\n')
            for line in lines[:-1]: self.change(line); self.run('execute',{})
            self.change(lines[-1])
        elif op=='copy_as_script':
            _rpc('clipboard',''.join(row['text'].partition(' ')[2]+'\n' if row['type']=='INPUT' else '# '+row['text']+'\n' for row in self.rows))
        elif op=='select_all':
            self.select(max(0,sum(len(text.encode())+1 for text in self.visible_lines())-1),0)
        elif op in ('select_set','select_word'):
            event=k.get('event',{})
            if 'mouse_region_x' not in event or 'mouse_region_y' not in event: return 'CANCELLED'
            x,y=event['mouse_region_x'],event['mouse_region_y']
            pos=self.pick(x,y,k)
            if op=='select_set':
                end=self.pick(event.get('end_mouse_region_x',x),event.get('end_mouse_region_y',y),k)
                self.select(pos,end)
            else:
                offset=0
                for text in self.visible_lines():
                    raw=text.encode()
                    if pos<=offset+len(raw):
                        column=len(raw[:offset+len(raw)-pos].decode(errors='ignore'))
                        before=self.selection()
                        for match in re.finditer(r'\w+|\s+|[^\w\s]+',text):
                            if match.start()<=column<match.end() or column==len(text)==match.end():
                                self.select(offset+len(text[match.end():].encode()),offset+len(text[match.start():].encode()))
                                break
                        return 'CANCELLED' if before==self.selection() else 'FINISHED'
                    offset+=len(raw)+1
                return 'CANCELLED'
        elif op=='banner':
            self.lang=self.lang or 'python'
            self.output('INFO','PYTHON INTERACTIVE CONSOLE '+sys.version.splitlines()[0])
            self.output('INFO','Convenience Imports: from mathutils import *; import math')
            self.output('INFO','Convenience Variables: C = bpy.context, D = bpy.data')
            self.locals.update({k:getattr(__import__('mathutils'),k) for k in ('Vector','Matrix','Quaternion','Euler','Color')})
            self.locals['math']=__import__('math')
        elif op=='language':
            self.lang=k.get('language','') or 'python'
            if self.lang!='python': raise ValueError(f'unknown console language {self.lang!r}')
            self.run('banner',{}); self.set_line('')
        elif op=='autocomplete':
            self.autocomplete()
        elif op=='execute':
            if self.lang!='python': raise RuntimeError(f'console language {self.lang!r} is unavailable')
            self.store()
            self.output('INPUT',('... ' if self.buffer else '>>> ')+self.current)
            with contextlib.redirect_stdout(io.StringIO()) as output:
                more=self.push(self.current)
            if output.getvalue(): self.output('OUTPUT',output.getvalue())
            indent=re.match(r'\s*',self.current).group() if more else ''
            if more and self.current.rstrip().endswith(':'): indent+=' '*4
            self.set_line(indent)
        else: raise ValueError(f'unsupported console operation {op!r}')
        return 'FINISHED'


_consoles={}


def _execute(msg):
    action=msg['action']
    if action=='exec':
        scope={'__name__':'__main__','__file__':msg['filename'],'bpy':bpy}
        with contextlib.redirect_stdout(io.StringIO()) as output,contextlib.redirect_stderr(io.StringIO()) as errors:
            exec(compile(msg['source'],msg['filename'],'exec'),scope)
        bpy._reports.extend(output.getvalue().splitlines())
        bpy._reports.extend(errors.getvalue().splitlines())
        return 'FINISHED'
    if action=='preset':
        menu=getattr(bpy.types,msg['menu_idname'])
        menu.bl_label=bpy.path.display_name(os.path.basename(msg['filename']),title_case=False)
        def callback(name):
            fn=getattr(menu,name,None)
            if fn is not None: fn(bpy.context,msg['filename'])
        callback('reset_cb')
        _execute({**msg,'action':'exec'})
        callback('post_cb')
        return 'FINISHED'
    if action=='reload': compat.reload_addons(); return 'FINISHED'
    if action=='addon':
        op,name=msg['id'],msg['module']
        if op=='enable': compat.enable(name,default_set=True)
        elif op=='disable':
            if not compat.disable(name,default_set=True): return 'CANCELLED'
        elif op=='refresh': compat.configure(msg['installed'])
        elif op in ('expand','show'):
            try: name=compat.addon_id(name)
            except ModuleNotFoundError: return 'FINISHED'
            data=bpy._preferences.addons.get(name)
            if data is None:
                data=bpy._preferences.addons[name]=type('AddonDisplay',(),{'show_expanded':False,'module':name,'preferences':None})()
            data.show_expanded=not data.show_expanded if op=='expand' else True
            if op=='show':
                bpy._preferences.active_section='ADDONS'; bpy._preferences.view.show_addons_enabled_only=False
                bpy._preferences.addon_filter='All'; bpy._preferences.addon_search=name.rsplit('.',1)[-1]
        return 'FINISHED'
    if action=='console':
        key=msg['space']
        console=_consoles.get(key)
        kinds=('OUTPUT','INPUT','INFO','ERROR')
        if console is None:
            console=_consoles[key]=_Console()
            console.restore_history(msg.get('history',[]))
            console.rows.extend({'type':kinds[kind],'text':text} for text,_,kind in msg.get('scrollback',[]))
            first,last=msg.get('selection',(0,0))
            if first!=last: console.select(first,last)
        console.prompt=msg.get('prompt') or ('... ' if console.buffer else '>>> ')
        console.lang=msg.get('language') or console.lang
        before_history=console.persisted_history()
        offset=len(console.rows)
        console.replace_scrollback=False
        result=console.run(msg['id'],msg['kwargs'])
        replace=console.replace_scrollback
        history=console.persisted_history()
        output=[[row['text'],0,kinds.index(row['type'])] for row in console.rows[0 if replace else offset:]]
        first,last=console.selection()
        return [result,console.lang,first,last,history if history!=before_history else None,replace,output]
    if action=='autocomplete_text':
        word=msg['prefix']
        words=set(re.findall(r'\b[^\W\d]\w*',msg['source']))
        words.update(rlcompleter.Completer({'bpy':bpy}).global_matches(word))
        return os.path.commonprefix([s for s in words if s.startswith(word)])
    if action=='dialog':
        return sorted(bpy._resume_dialog(msg))
    if action=='draw':
        return bpy._draw_region(msg['space'],msg['view'])
    if action=='panels':
        return bpy._record_panels('PROPERTIES')
    if action=='xr_start':
        bpy._xr_start_handlers()
        return None
    if action in ('operator','poll'):
        mode=bpy._overrides[-1].get('operator_context')
        result=bpy._local_op(msg['id'],action=='poll',msg.get('kwargs',{}),mode)
        return sorted(result) if isinstance(result,set) else result
    raise ValueError(f'unknown Python request {action!r}')


def serve(receive,send):
    global _active
    while True:
        msg,addons,overrides,scratch,import_paths=receive()
        try:
            _active=True
            bpy.app.tempdir=scratch+os.sep
            if import_paths: sys.path.extend(p for p in import_paths if p not in sys.path)
            compat.configure(addons,import_paths or ())
            bpy._reports.clear()
            bpy._bind(overrides)
            readonly=msg['action'] in ('poll','draw','panels')
            if not readonly: bpy._timers_due()
            result=_execute(msg)
            if not readonly: bpy._flush_notifications()
            elif msg['action']=='panels': bpy._pending_notifications.clear()
            # Call-based timers are serviced while a session context is available.
            if msg['action'] not in ('poll','draw','panels','console','autocomplete_text'):
                panels=bpy._record_panels()
            else: panels=None
            repeatable=[idname for idname,cls in bpy._operators.items()
                        if {'REGISTER','UNDO'} <= set(getattr(cls,'bl_options',()))]
            reply={'value':result,'operators':list(bpy._operators),'repeatable_operators':repeatable,
                   'addons':list(compat._enabled),'reports':list(bpy._reports),
                   'draw_spaces':sorted({handler[0] for handler in bpy._draw_handlers.values()})}
            if panels is not None: reply['panels']=panels
        except BaseException:
            bpy._pending_notifications.clear()
            send(['error',traceback.format_exc()])
        else:
            send(['done',reply])
        finally:
            _active=False
