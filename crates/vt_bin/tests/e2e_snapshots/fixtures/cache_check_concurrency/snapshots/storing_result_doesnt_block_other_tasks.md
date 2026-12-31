# storing_result_doesnt_block_other_tasks

## `vt run test-store`

Other tasks run while write's output is archived.

```
$ vtt hold-reads input.txt .barrier ⊘ cache disabled
$ vtt barrier .barrier held 2 ⊘ cache disabled
$ vtt barrier .barrier written 2 ⊘ cache disabled
$ vtt barrier .barrier written 2
$ vtt print one ⊘ cache disabled
one
$ vtt print two ⊘ cache disabled
two
$ vtt print three ⊘ cache disabled
three
$ vtt barrier .barrier released 2 ⊘ cache disabled
$ vtt print done ⊘ cache disabled
done
---
vt run: 0/1 cache hit (0%), 9/9 successful. (Run `vt run --last-details` for full details)
```
