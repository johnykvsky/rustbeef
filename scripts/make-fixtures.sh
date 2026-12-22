#!/bin/sh
# Makes the audio files the tests of rustbeef-core use. Needs ffmpeg.
# Two rising tones, 3 seconds: any shift in time or missing piece shows.
set -eu
cd "$(dirname "$0")/../crates/rustbeef-core/tests/fixtures"
ff() { ffmpeg -hide_banner -loglevel error -y "$@"; }
lossless="-fflags +bitexact -map_metadata -1"

ff -f lavfi -i "aevalsrc=0.4*sin(2*PI*(200*t+300*t*t))|0.3*sin(2*PI*(900*t-100*t*t)):s=44100:d=3" -c:a pcm_s16le $lossless full.wav
# Cut in the middle of a wave, not at a multiple of any codec's block.
ff -i full.wav -af atrim=end_sample=61234 -c:a pcm_s16le $lossless a.wav
ff -i full.wav -af atrim=start_sample=61234,asetpts=PTS-STARTPTS -c:a pcm_s16le $lossless b.wav
for part in full a b; do
    ff -i $part.wav -c:a flac $part.flac
    ff -i $part.wav -c:a libvorbis -q:a 6 $part.ogg
    ff -i $part.wav -c:a libmp3lame -b:a 192k $part.mp3
    ff -i $part.wav -c:a aac -b:a 192k $lossless $part.m4a
done
# No length header: the length has to be guessed.
ff -i full.wav -c:a libmp3lame -q:a 4 -write_xing 0 noheader.mp3
# Long enough for many Ogg pages.
ff -f lavfi -i "aevalsrc=0.4*sin(2*PI*(200*t+50*t*t))|0.3*sin(2*PI*(3000*t-60*t*t)):s=44100:d=20" -c:a libvorbis -q:a 1 long.ogg
# 24 bit.
ff -i full.wav -af volume=0.7 -c:a flac -sample_fmt s32 $lossless deep.flac
ff -i deep.flac -c:a alac $lossless deep.m4a
rm a.wav b.wav

# The same tags in every format, and a cue sheet inside a FLAC. Needs metaflac.
for kind in flac mp3 ogg wav m4a aiff; do
    codec="-c copy"
    from=a.$kind
    case $kind in
        wav) codec="-c:a pcm_s16le" from=a.flac ;;
        aiff) codec="-c:a pcm_s16be -write_id3v2 1" from=a.flac ;;
    esac
    ff -i $from $codec -metadata title="Zażółć gęślą" -metadata artist="Jan Óskar" \
        -metadata album="Płyta" -metadata album_artist="Różni" -metadata track=3/12 \
        -metadata disc=2/2 -metadata date=1998-05-17 -metadata genre=Jazz tagged.$kind
done
cp full.flac embedded.flac
metaflac --set-tag=CUESHEET='FILE "whatever.wav" WAVE
TRACK 01 AUDIO
TITLE "First"
INDEX 01 00:00:00
TRACK 02 AUDIO
TITLE "Second"
INDEX 01 00:01:25' embedded.flac

# Loudness in the tags.
cp a.flac gain.flac
metaflac --set-tag=REPLAYGAIN_TRACK_GAIN="-6.02 dB" --set-tag=REPLAYGAIN_TRACK_PEAK=0.400000 \
    --set-tag=REPLAYGAIN_ALBUM_GAIN="+3.00 dB" --set-tag=REPLAYGAIN_ALBUM_PEAK=0.900000 gain.flac
for kind in mp3 ogg; do
    ff -i a.$kind -c copy -metadata REPLAYGAIN_TRACK_GAIN="-6.02 dB" -metadata REPLAYGAIN_TRACK_PEAK=0.400000 \
        -metadata REPLAYGAIN_ALBUM_GAIN="+3.00 dB" -metadata REPLAYGAIN_ALBUM_PEAK=0.900000 gain.$kind
done
