"""Independent reference: numpy 2.0.2, kaldi-native-fbank 1.21.1, onnxruntime 1.19.2.
The reference transcripts validate implementation consistency, not word accuracy.
"""
from pathlib import Path
import wave, json
import numpy as np
import onnxruntime as ort
import kaldi_native_fbank as knf
root=Path(__file__).resolve().parents[2]
options=ort.SessionOptions(); options.intra_op_num_threads=2; options.inter_op_num_threads=1
s=ort.InferenceSession(str(root/'model/sensevoice-small.int8.onnx'),options,providers=['CPUExecutionProvider'])
meta=s.get_modelmeta().custom_metadata_map
mean=np.fromstring(meta['neg_mean'],sep=',',dtype=np.float32)
std=np.fromstring(meta['inv_stddev'],sep=',',dtype=np.float32)
tokens=[line.rsplit(' ',1)[0] for line in (root/'model/sensevoice-tokens.txt').read_text().splitlines()]
for lang in ['zh','en','silence']:
    if lang=='silence':
        pcm=np.zeros(16000,dtype=np.int16)
    else:
        with wave.open(str(root/'tests/fixtures'/('sensevoice-'+lang+'.wav')),'rb') as w:
            assert w.getframerate()==16000 and w.getnchannels()==1 and w.getsampwidth()==2
            pcm=np.frombuffer(w.readframes(w.getnframes()),dtype=np.int16)
    opts=knf.FbankOptions(); opts.frame_opts.dither=0; opts.frame_opts.window_type='hamming'; opts.frame_opts.snip_edges=True; opts.mel_opts.num_bins=80; opts.mel_opts.high_freq=0
    f=knf.OnlineFbank(opts); f.accept_waveform(16000,pcm.astype(np.float32)); f.input_finished()
    a=np.stack([f.get_frame(i) for i in range(f.num_frames_ready)])
    lfr=np.stack([np.concatenate([a[min(max(i+j-3,0),len(a)-1)] for j in range(7)]) for i in range(0,len(a),6)])
    x=(lfr+mean)*std
    logits=s.run(None,{'x':x[np.newaxis], 'x_length':np.array([len(x)],np.int32),'language':np.array([0],np.int32),'text_norm':np.array([14],np.int32)})[0][0]
    ids=logits.argmax(-1); uniq=[int(v) for i,v in enumerate(ids) if v!=0 and (i==0 or v!=ids[i-1])]
    text=''.join(tokens[i] for i in uniq[4:] if not tokens[i].startswith('<|')).replace('▁',' ').strip()
    print(lang,repr(text),[tokens[i] for i in uniq[:4]])
