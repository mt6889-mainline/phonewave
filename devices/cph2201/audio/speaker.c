// SPDX-License-Identifier: MIT
/* Mono peak control for the unboosted Reno5 Pro speaker. */
#include <lv2/core/lv2.h>
#include <math.h>
#include <stdlib.h>

#define SPEAKER_URI "urn:phonewave:cph2201:speaker"
#define MAKEUP 1.1885022f /* +1.5 dB */
#define CEILING 0.94f

struct speaker {
	const float *in;
	float *out;
	float gain, release;
	uint32_t hold, hold_frames;
};

static LV2_Handle create(const LV2_Descriptor *descriptor, double rate,
			 const char *bundle, const LV2_Feature *const *features)
{
	struct speaker *s = calloc(1, sizeof(*s));

	if (!s)
		return NULL;
	s->gain = MAKEUP;
	s->hold_frames = (uint32_t)(0.010 * rate);
	s->release = 1.0f / (0.100 * rate);
	return s;
}

static void connect_port(LV2_Handle handle, uint32_t port, void *data)
{
	struct speaker *s = handle;

	if (port == 0)
		s->in = data;
	else if (port == 1)
		s->out = data;
}

static void activate(LV2_Handle handle)
{
	struct speaker *s = handle;

	s->gain = MAKEUP;
	s->hold = 0;
}

static void run(LV2_Handle handle, uint32_t frames)
{
	struct speaker *s = handle;

	for (uint32_t i = 0; i < frames; i++) {
		float x = s->in[i];
		float peak = fabsf(x);

		/* Hold peaks across cycles, then recover over 100 ms. */
		if (s->hold)
			s->hold--;
		else
			s->gain += (MAKEUP - s->gain) * s->release;
		if (peak * s->gain > CEILING) {
			s->gain = CEILING / peak;
			s->hold = s->hold_frames;
		}
		s->out[i] = x * s->gain;
	}
}

static const LV2_Descriptor speaker = {
	.URI = SPEAKER_URI,
	.instantiate = create,
	.connect_port = connect_port,
	.activate = activate,
	.run = run,
	.cleanup = free,
};

LV2_SYMBOL_EXPORT const LV2_Descriptor *lv2_descriptor(uint32_t index)
{
	return index == 0 ? &speaker : NULL;
}
