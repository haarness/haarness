#!/usr/bin/env python3
"""Opt-in provider discovery, tool continuation and multi-turn verification.

Use environment API keys and/or --auth-file pointing at an existing Haarness
credential store. Only synthetic fixtures are sent. Credentials are never copied
into evidence; a supplied store may refresh OAuth credentials normally.

--scenarios picks what each model must do (default: tools):
  tools      read two files in sequence, then read another in a second turn
  reasoning  answer a small arithmetic question with visible reasoning at the highest effort
  image      name the colour of an attached PNG
  schema     return a file's marker as workflow structured output (ctx.agent schema)
  cost       report usage and a price for every turn
  fallback   also run the tool turns with a level the model lacks (none/minimal); the server must pick a valid one
  coding     fix a failing unit test (bash, read or grep, edit or apply_patch, bash again), then add a
             function and its test in a follow-up turn; the harness runs the tests itself after each turn
  long       find a marker near the end of a message of about 30,000 tokens
  pdf        read a PDF and a text file with the read tool, then answer a later turn: a provider that takes no
             PDF must still answer every turn of a chat that holds one

A model written as `provider/model>provider2/model2` switches the chat to the second model between the
coding scenario's two turns, as the model picker does. --config appends a file's TOML to the private
workspace configuration, and --global-config writes the private profile's global one (where a provider's
base_url may point at a recording proxy).
The image scenario is skipped for a model whose catalog entry takes no images.
"""
import argparse
import base64
import concurrent.futures
import json
import os
import pathlib
import queue
import re
import shutil
import secrets
import subprocess
import tempfile
import threading
import time
import urllib.request
import uuid
import zlib
import e2e_env  # noqa: F401 (usage statistics stay off for every Haarness this script starts)

CANDIDATES = {
    'openai': ['gpt-6.3-astra', 'gpt-6.2-sol', 'gpt-6.2-astra', 'gpt-6.1-terra', 'gpt-6.1-sol', 'gpt-6-astra', 'gpt-6-sol', 'gpt-6-luna', 'gpt-5.6-sol', 'gpt-5.6-terra', 'gpt-5.6-luna', 'gpt-5.5', 'gpt-5.4-mini', 'gpt-4.1'],
    'anthropic': ['claude-opus-5-6', 'claude-sonnet-5-6', 'claude-haiku-5-5', 'claude-opus-5-5', 'claude-sonnet-5-5', 'claude-fable-5-2', 'claude-fable-5-1', 'claude-opus-5', 'claude-sonnet-5', 'claude-fable-5', 'claude-opus-4-8', 'claude-opus-4-7', 'claude-opus-4-6', 'claude-sonnet-4-6', 'claude-haiku-4-5', 'claude-opus-4-5-20251101'],
    'gemini': ['gemini-4-hydrogen', 'gemini-helium', 'gemini-4-carbon', 'gemini-4-neon', 'gemini-3.8-flash', 'gemini-3.7-flash', 'gemini-3.6-flash', 'gemini-3.5-flash', 'gemini-3.5-flash-lite', 'gemini-3.1-flash-lite', 'gemini-3.1-pro-preview', 'gemini-3-flash-preview'],
    'xai': ['grok-4.7', 'grok-4.3'],
    'deepseek': ['deepseek-flash', 'deepseek-v4-pro'],
    'mistral': ['mistral-large-4-0', 'mistral-5-flash', 'mistral-medium-3-5', 'mistral-small-latest', 'mistral-large-latest'],
    'groq': ['openai/gpt-oss-120b', 'openai/gpt-oss-20b'],
    'zai': ['glm-5.4', 'glm-5.3', 'glm-5.3-flashx-legal'],
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--auth-file', type=pathlib.Path)
    parser.add_argument('--providers', default=','.join(CANDIDATES))
    parser.add_argument('--models', help='Comma-separated provider/model pairs; absent models fail')
    parser.add_argument('--workers', type=int, default=2)
    parser.add_argument('--timeout', type=int, default=180)
    parser.add_argument('--scenarios', default='tools', help='Comma-separated: tools,reasoning,image,schema,cost,fallback,coding,long,pdf')
    parser.add_argument('--config', type=pathlib.Path, help='TOML appended to the workspace configuration')
    parser.add_argument('--global-config', type=pathlib.Path, help='TOML for the private profile\'s global configuration (a project cannot move a provider\'s base_url)')
    args = parser.parse_args()
    scenarios = set(args.scenarios.split(','))
    binary = pathlib.Path(os.environ.get('HAARNESS_BIN', 'target/debug/haarness')).resolve()
    root = pathlib.Path(tempfile.mkdtemp(prefix='haarness-models-live-')).resolve()
    workspace = root/'workspace'
    (workspace/'.haarness').mkdir(parents=True)
    config = '[permissions]\nread="allow"\nexternal_directory="deny"\n[providers.ollama]\nenabled=false\n[providers.lmstudio]\nenabled=false\n'
    if args.config:
        config += '\n'+args.config.read_text()
    (workspace/'.haarness/config.toml').write_text(config)
    if args.global_config:
        (root/'profile/config').mkdir(parents=True)
        (root/'profile/config/config.toml').write_text(args.global_config.read_text())
    token = secrets.token_hex(24)
    env = {**os.environ, 'HAARNESS_DATA_DIR': str(root/'profile'), 'HAARNESS_SERVER_TOKEN': token}
    env.pop('HAARNESS_TEST_PROVIDER', None)
    auth_link = root/'profile/data/auth.json'
    if args.auth_file:
        source = args.auth_file.expanduser().resolve(strict=True)
        auth_link.parent.mkdir(parents=True)
        auth_link.symlink_to(source)
    ready = queue.Queue()
    log = (root/'server.log').open('w')
    process = subprocess.Popen([str(binary), '--workspace', str(workspace), '--trust-project', 'serve', '--port', '0'], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=log, text=True)

    def reader():
        for line in process.stdout:
            found = re.search(r'Haarness server listening on (http://\S+)', line)
            if found:
                ready.put(found[1])
        ready.put(None)

    threading.Thread(target=reader, daemon=True).start()
    results, skipped = [], []
    print('Evidence: '+str(root), flush=True)
    try:
        url = ready.get(timeout=90)
        assert url, 'Private server failed to start'

        def api(path, value=None, method=None):
            request = urllib.request.Request(url+path, data=None if value is None else json.dumps(value).encode(), headers={'Authorization': 'Bearer '+token, 'Content-Type': 'application/json'}, method=method)
            with urllib.request.urlopen(request, timeout=30) as response:
                body = response.read()
                return json.loads(body) if body else None

        catalog = api('/v1/providers/refresh', {}, 'POST')
        selected = {p['id']: p for p in catalog if p['id'] in args.providers.split(',') and p['authenticated']}
        (root/'catalog.json').write_text(json.dumps(selected, indent=2))
        for provider in selected.values():
            assert len({m['id'] for m in provider['models']}) == len(provider['models'])
            print('CATALOG '+provider['id']+': '+str(len(provider['models']))+' unique models', flush=True)
        cases = []
        switches = {}
        explicit = None
        if args.models:
            explicit = []
            for value in args.models.split(','):
                value, _, target = value.partition('>')
                explicit.append(value.split('/', 1))
                if target:
                    switches[tuple(explicit[-1])] = target.split('/', 1)
        requested = explicit or [(provider, model) for provider in args.providers.split(',') for model in CANDIDATES.get(provider, [])]
        listed = {}

        def model_info(provider, model):
            return next((m for m in selected.get(provider, {}).get('models', []) if m['id'] == model), None)

        for provider, model in requested:
            info = model_info(provider, model)
            target = switches.get((provider, model))
            if info is None or (target and model_info(*target) is None):
                missing = provider+'/'+model if info is None else '/'.join(target)
                item = {'provider': provider, 'model': model, 'status': 'unavailable', 'reason': missing+' is not in the authenticated live catalog'}
                (results if explicit else skipped).append(item)
                continue
            listed[(provider, model)] = info
            efforts = info['reasoningEfforts']
            effort = 'low' if 'low' in efforts else ('high' if 'high' in efforts else None)
            cases.append((provider, model, effort))
            if 'reasoning' in scenarios and efforts:
                cases.append((provider, model, 'reasoning:'+efforts[-1]))
            missing = next((level for level in ['none', 'minimal'] if efforts and level not in efforts), None)
            if 'fallback' in scenarios and missing:
                cases.append((provider, model, missing))
            # Verify the newly supported reasoning-off contract separately.
            if provider == 'openai' and model in ['gpt-6-sol', 'gpt-6-luna'] and 'none' in efforts:
                cases.append((provider, model, 'none'))
        assert cases, 'No requested provider/model is available'

        def png(width, height, rgb):
            def chunk(kind, data):
                return len(data).to_bytes(4, 'big')+kind+data+zlib.crc32(kind+data).to_bytes(4, 'big')
            rows = b''.join(b'\x00'+bytes(rgb)*width for _ in range(height))
            header = width.to_bytes(4, 'big')+height.to_bytes(4, 'big')+bytes([8, 2, 0, 0, 0])
            return b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR', header)+chunk(b'IDAT', zlib.compress(rows))+chunk(b'IEND', b'')

        def wait_turn(admitted):
            deadline = time.monotonic()+args.timeout
            while time.monotonic() < deadline:
                status = api('/v1/turns/'+admitted['id'])
                if status['status'] in ['completed', 'failed', 'cancelled', 'interrupted']:
                    return status
                time.sleep(.15)
            return status

        def run_reasoning(thread, effort, report):
            admitted = api('/v1/threads/'+thread['id']+'/turns', {'requestId': str(uuid.uuid4()), 'reasoningEffort': effort, 'text': 'Without tools: what is the smallest positive integer n with n mod 7 = 3, n mod 11 = 5 and n mod 13 = 4? Check each remainder, then reply with only n.'})
            status = wait_turn(admitted)
            assert status['status'] == 'completed', 'Turn '+status['status']
            items = api('/v1/threads/'+thread['id']+'/items')
            texts = [item['data'].get('text', '') for item in items if item['data']['type'] == 'assistant_message']
            reasoning = ''.join(item['data'].get('text', '') for item in items if item['data']['type'] == 'reasoning')
            assert texts and '654' in texts[-1], 'Wrong or missing answer: '+(texts[-1][:200] if texts else '')
            # OpenAI's `auto` summaries may be empty when the model reasons only briefly, through
            # a router (`openai/…`) as well.
            openai = thread['provider'] == 'openai' or str(thread.get('model', '')).startswith('openai/')
            assert reasoning.strip() or openai, 'No visible reasoning at effort '+effort
            report.update(reasoning_chars=len(reasoning))

        def run_image(thread, effort, report):
            if not listed[(thread['provider'], thread['model'])]['images']:
                report['image'] = 'skipped: the catalog entry takes no images'
                return
            data = 'data:image/png;base64,'+base64.b64encode(png(64, 64, (220, 30, 30))).decode()
            value = {'requestId': str(uuid.uuid4()), 'text': 'What single colour fills the attached image? Reply with one lowercase word.', 'attachments': [data]}
            if effort:
                value['reasoningEffort'] = effort
            status = wait_turn(api('/v1/threads/'+thread['id']+'/turns', value))
            assert status['status'] == 'completed', 'Turn '+status['status']
            items = api('/v1/threads/'+thread['id']+'/items')
            texts = [item['data'].get('text', '') for item in items if item['data']['type'] == 'assistant_message']
            assert texts and 'red' in texts[-1].lower(), 'Image colour not recognized: '+(texts[-1][:200] if texts else '')

        def run_schema(provider, model, effort, directory, report):
            marker = 'schema-'+secrets.token_hex(8)
            target = directory/'schema.txt'
            target.write_text('The verification marker is '+marker+'.\n')
            source = (
                "export const meta = { name: 'schema-check', phases: ['read'] };\n"
                "phase('read');\n"
                "const result = await agent('Use the read tool to read "+str(target.relative_to(workspace))+" and return the verification marker it contains.', "
                "{ schema: { type: 'object', properties: { marker: { type: 'string' } }, required: ['marker'], additionalProperties: false } });\n"
                "return result.data;\n"
            )
            value = {'source': source, 'model': provider+'/'+model}
            if effort:
                value['variant'] = effort
            run = api('/v1/workflows/run', value)
            deadline = time.monotonic()+args.timeout
            while run['status'] == 'running' and time.monotonic() < deadline:
                time.sleep(.3)
                run = api('/v1/workflows/runs/'+run['id'])
            report['workflow'] = run['id']
            assert run['status'] == 'completed', 'Workflow '+run['status']+': '+json.dumps(run.get('error') or run.get('logs', [])[-3:])[:400]
            assert run.get('result') == {'marker': marker}, 'Structured result: '+json.dumps(run.get('result'))[:200]

        def run_coding(thread, directory, turn, report, target):
            project = directory/'shop'
            (project/'shop').mkdir(parents=True)
            (project/'tests').mkdir()
            (project/'shop/__init__.py').write_text('')
            (project/'tests/__init__.py').write_text('')
            (project/'shop/pricing.py').write_text(
                '"""Prices for a small shop."""\n\n\n'
                'def subtotal(items):\n    """Sum of price times quantity."""\n    return sum(item["price"] * item["qty"] for item in items)\n\n\n'
                'def apply_discount(total, percent):\n    """Take `percent` percent off `total`."""\n    return total - total * percent\n\n\n'
                'def format_price(value):\n    return f"${value:,.2f}"\n')
            (project/'shop/catalog.py').write_text(
                'from shop.pricing import apply_discount, format_price\n\n\n'
                'def sale_label(price, percent):\n    return format_price(apply_discount(price, percent))\n')
            tests = (
                'import unittest\n\nfrom shop.pricing import apply_discount, format_price, subtotal\n\n\n'
                'class PricingTest(unittest.TestCase):\n'
                '    def test_subtotal(self):\n        self.assertEqual(subtotal([{"price": 2.5, "qty": 4}, {"price": 1.0, "qty": 1}]), 11.0)\n\n'
                '    def test_discount(self):\n        self.assertAlmostEqual(apply_discount(200.0, 10), 180.0)\n\n'
                '    def test_format(self):\n        self.assertEqual(format_price(1234.5), "$1,234.50")\n\n\n'
                'if __name__ == "__main__":\n    unittest.main()\n')
            (project/'tests/test_pricing.py').write_text(tests)
            folder = str(project.relative_to(workspace))

            def unit_tests(extra=''):
                if extra:
                    (project/'tests/test_hidden.py').write_text(extra)
                try:
                    done = subprocess.run(['python3', '-m', 'unittest', 'discover', '-s', 'tests', '-t', '.'], cwd=project, capture_output=True, text=True, timeout=60)
                finally:
                    (project/'tests/test_hidden.py').unlink(missing_ok=True)
                    shutil.rmtree(project/'tests/__pycache__', ignore_errors=True)
                return done.returncode == 0, done.stderr[-400:]

            def kinds(items, since):
                return {item['data'].get('name') for item in items[since:] if item['data']['type'] == 'tool_call'}

            items = turn('The unit tests in the folder '+folder+' fail. From that folder run `python3 -m unittest discover -s tests -t .` with the bash tool, '
                         'find the bug in the shop package (grep or read the code), and fix the code, not the tests, with your file editing tool, not a shell command. Run the tests again; when they pass, reply with the word FIXED.', 'FIXED')
            first = kinds(items, 0)
            passed, output = unit_tests()
            assert passed, 'Tests still fail after the fix: '+output
            assert (project/'tests/test_pricing.py').read_text() == tests, 'The model changed the tests instead of the code'
            assert 'bash' in first and first & {'edit', 'multiedit', 'apply_patch', 'write'}, 'Expected bash and an edit in the first coding turn, saw '+str(sorted(first))
            report['coding_turn1_tools'] = sorted(first)
            since = len(items)
            if target:
                saved = api('/v1/threads/'+thread['id'], {'provider': target[0], 'model': target[1]}, 'PATCH')
                assert (saved['provider'], saved['model']) == tuple(target), 'Model switch was not saved'
                report['switched_to'] = '/'.join(target)
            items = turn('In the same folder add a function `total_with_tax(items, rate_percent)` to shop/pricing.py that returns the subtotal of the items '
                         'plus that percentage of tax, rounded to 2 decimals. Add a test for it to tests/test_pricing.py, run the tests, and reply with ADDED when they pass.', 'ADDED')
            second = kinds(items, since)
            passed, output = unit_tests(
                'import unittest\n\nfrom shop.pricing import total_with_tax\n\n\n'
                'class HiddenTest(unittest.TestCase):\n    def test_tax(self):\n'
                '        self.assertAlmostEqual(total_with_tax([{"price": 10.0, "qty": 2}], 8), 21.6)\n')
            assert passed, 'The follow-up function is wrong or the tests fail: '+output
            assert 'total_with_tax' in (project/'tests/test_pricing.py').read_text(), 'No test was added for total_with_tax'
            report['coding_turn2_tools'] = sorted(second)
            report['coding_tool_calls'] = sum(item['data']['type'] == 'tool_call' for item in items)

        def run_long(turn, report):
            marker = 'release-'+secrets.token_hex(6)
            words = ['alpha', 'build', 'cache', 'delta', 'error', 'fetch', 'graph', 'hello', 'index', 'json', 'kernel', 'lint']
            lines = []
            for number in range(1, 1601):
                lines.append('%04d %s step %s finished in %d ms with status ok' % (number, words[number % 12], words[(number * 7) % 12], (number * 37) % 997))
                if number == 1500:
                    lines.append('NOTE the release code for this build is '+marker)
            text = 'Below is a build log. Without tools, reply with only the release code it mentions.\n\n'+'\n'.join(lines)
            turn(text, marker)
            report['long_chars'] = len(text)

        def pdf(text):
            stream = ('BT /F1 18 Tf 20 70 Td ('+text+') Tj ET').encode()
            objects = [
                b'<< /Type /Catalog /Pages 2 0 R >>',
                b'<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
                b'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 144] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>',
                b'<< /Length '+str(len(stream)).encode()+b' >>\nstream\n'+stream+b'\nendstream',
                b'<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>',
            ]
            document, offsets = b'%PDF-1.4\n', []
            for number, body in enumerate(objects, 1):
                offsets.append(len(document))
                document += str(number).encode()+b' 0 obj\n'+body+b'\nendobj\n'
            xref = len(document)
            document += b'xref\n0 '+str(len(objects)+1).encode()+b'\n0000000000 65535 f \n'+b''.join(b'%010d 00000 n \n' % offset for offset in offsets)
            return document+b'trailer\n<< /Size '+str(len(objects)+1).encode()+b' /Root 1 0 R >>\nstartxref\n'+str(xref).encode()+b'\n%%EOF\n'

        def run_pdf(directory, turn, report):
            document = directory/'report.pdf'
            document.write_bytes(pdf('Quarterly report: sales rose.'))
            marker = 'pdf-'+secrets.token_hex(8)
            notes = directory/'notes.txt'
            notes.write_text(marker+'\n')
            turn('Use the read tool to read '+str(document.relative_to(workspace))+', then '+str(notes.relative_to(workspace))+'. Reply with only the marker in the second file.', marker)
            later_marker = 'later-'+secrets.token_hex(8)
            later = directory/'later.txt'
            later.write_text(later_marker+'\n')
            turn('Now read '+str(later.relative_to(workspace))+' with the read tool and reply with only its marker.', later_marker)
            report['pdf'] = 'answered two turns after reading a PDF'

        def check_cost(thread, report):
            usage = api('/v1/threads/'+thread['id']+'/usage')
            report.update(input_tokens=usage['inputTokens'], output_tokens=usage['outputTokens'], cache_read_tokens=usage['cacheReadTokens'], cache_write_tokens=usage['cacheWriteTokens'], cost_usd=usage['costUsd'])
            assert usage['inputTokens'] > 0 and usage['outputTokens'] > 0, 'No usage reported'
            assert usage['costUsd'] is not None and not usage['costIncomplete'], 'Turn without a price'

        def run_case(case):
            provider, model, effort = case
            label = provider+'/'+model+'@'+str(effort)
            if effort and effort.startswith('reasoning:'):
                effort = effort.split(':', 1)[1]
                report = {'provider': provider, 'model': model, 'effort': effort, 'scenario': 'reasoning'}
                started = time.monotonic()
                thread = None
                try:
                    thread = api('/v1/threads', {'title': 'Reasoning verification '+label, 'provider': provider, 'model': model})
                    run_reasoning(thread, effort, report)
                    if 'cost' in scenarios:
                        check_cost(thread, report)
                    report.update(status='passed')
                except Exception as error:
                    report.update(status='failed', error=str(error)[:500])
                finally:
                    if thread:
                        items = api('/v1/threads/'+thread['id']+'/items')
                        (root/(thread['id']+'.json')).write_text(json.dumps(items, indent=2))
                        report['errors'] = [item['data'] for item in items if item['data']['type'] == 'error']
                    report['seconds'] = round(time.monotonic()-started, 2)
                print(report['status'].upper()+' '+label+' '+str(report['seconds'])+'s '+report.get('error', ''), flush=True)
                return report
            directory = workspace/uuid.uuid4().hex
            directory.mkdir()
            marker = 'proof-'+secrets.token_hex(10)
            second = directory/('detail-'+secrets.token_hex(5)+'.txt')
            first = directory/'start.txt'
            first.write_text('The next file is '+str(second.relative_to(workspace))+'. Read it to learn the verification marker.\n')
            second.write_text(marker+'\n')
            report = {'provider': provider, 'model': model, 'effort': effort}
            started = time.monotonic()
            thread = None
            try:
                thread = api('/v1/threads', {'title': 'Model verification '+label, 'provider': provider, 'model': model})
                report['thread'] = thread['id']

                def turn(text, proof):
                    value = {'requestId': str(uuid.uuid4()), 'text': text}
                    if effort is not None:
                        value['reasoningEffort'] = effort
                    admitted = api('/v1/threads/'+thread['id']+'/turns', value)
                    deadline = time.monotonic()+args.timeout
                    while time.monotonic() < deadline:
                        status = api('/v1/turns/'+admitted['id'])
                        if status['status'] in ['completed', 'failed', 'cancelled', 'interrupted']:
                            break
                        time.sleep(.15)
                    assert status['status'] == 'completed', 'Turn '+status['status']
                    items = api('/v1/threads/'+thread['id']+'/items')
                    texts = [item['data'].get('text', '') for item in items if item['data']['type'] == 'assistant_message']
                    assert texts and proof in texts[-1], 'Missing random file proof in final answer'
                    return items

                done = []
                if 'tools' in scenarios:
                    run_tools(thread, directory, turn, marker, first, report)
                    done.append('tools')
                if 'coding' in scenarios:
                    run_coding(thread, directory, turn, report, switches.get((provider, model)))
                    done.append('coding')
                if 'long' in scenarios:
                    run_long(turn, report)
                    done.append('long')
                if 'pdf' in scenarios:
                    run_pdf(directory, turn, report)
                    done.append('pdf')
                if 'image' in scenarios:
                    run_image(thread, effort, report)
                    done.append('image')
                if 'schema' in scenarios:
                    run_schema(provider, model, effort, directory, report)
                    done.append('schema')
                if 'cost' in scenarios:
                    check_cost(thread, report)
                    done.append('cost')
                saved = api('/v1/threads/'+thread['id'])
                expected = tuple(switches.get((provider, model)) or (provider, model)) if 'coding' in scenarios else (provider, model)
                assert (saved['provider'], saved['model']) == expected, 'Model selection changed'
                report.update(status='passed', scenarios=done)
            except Exception as error:
                report.update(status='failed', error=str(error)[:500])
            finally:
                if thread:
                    items = api('/v1/threads/'+thread['id']+'/items')
                    # Evidence contains synthetic conversation only, no auth values.
                    (root/(thread['id']+'.json')).write_text(json.dumps(items, indent=2))
                    report['errors'] = [item['data'] for item in items if item['data']['type'] == 'error']
                report['seconds'] = round(time.monotonic()-started, 2)
            print(report['status'].upper()+' '+label+' '+str(report['seconds'])+'s '+report.get('error', ''), flush=True)
            return report

        def run_tools(thread, directory, turn, marker, first, report):
            items = turn('Use the read tool to read '+str(first.relative_to(workspace))+', then read the file named inside it. Reply with only the verification marker from the second file.', marker)
            calls = [item for item in items if item['data']['type'] == 'tool_call']
            tool_results = [item for item in items if item['data']['type'] == 'tool_result']
            assert len(calls) >= 2 and len(tool_results) >= 2, 'Sequential tool round trip missing'
            next_marker = 'followup-'+secrets.token_hex(10)
            followup = directory/'followup.txt'
            followup.write_text(next_marker+'\n')
            items = turn('Now read '+str(followup.relative_to(workspace))+' with the read tool and reply with only its new marker.', next_marker)
            all_calls = [item for item in items if item['data']['type'] == 'tool_call']
            assert len(all_calls) > len(calls), 'Follow-up did not execute a new tool'
            report.update(tool_calls=len(all_calls), turns=2)

        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.workers)) as pool:
            for result in pool.map(run_case, cases):
                results.append(result)
                (root/'results.json').write_text(json.dumps({'results': results, 'skipped': skipped}, indent=2))
        refreshed = api('/v1/providers/refresh', {}, 'POST')
        assert set(p['id'] for p in refreshed) == set(p['id'] for p in catalog)
        passed = sum(result['status'] == 'passed' for result in results)
        print(json.dumps({'passed': passed, 'failed': len(results)-passed, 'unavailable': len(skipped), 'evidence': str(root)}), flush=True)
        return 0 if passed == len(results) else 1
    finally:
        process.terminate()
        try:
            process.wait(timeout=15)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        log.close()
        if auth_link.is_symlink():
            auth_link.unlink()


if __name__ == '__main__':
    raise SystemExit(main())
